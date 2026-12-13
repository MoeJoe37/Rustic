//! HTML §10 Web Workers: `Worker`, `SharedWorker`, `WorkerGlobalScope`,
//! `DedicatedWorkerGlobalScope`, `SharedWorkerGlobalScope`, `WorkerLocation`,
//! `WorkerNavigator`, and `importScripts()`.
//!
//! Each worker executes in its own isolated [`rustic_js::runtime::Agent`] with
//! bounded heap and step budgets and a deterministic host pump
//! ([`super::pump_workers`]). Messages cross the agent boundary via
//! [`super::structured_clone`] (`SerializedWithTransfer`), preserving
//! `ArrayBuffer` detach/transfer, `MessagePort`, `ImageBitmap`, and
//! transferable streams.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use rustic_dom::Document;
use rustic_js::Source;
use rustic_js::module::{GraphLimits, ModuleGraph, ModuleRequest};
use rustic_js::runtime::{
    Abrupt, Agent, HostRoot, JsResult, JsStr, ObjectId, PropertyDescriptor, Serialized,
    Transferred, Value,
};
use rustic_storage::{Profile, StorageKey};
use rustic_url::Url;

use super::events::{self, define_method, fire_at_object, message_event};
use super::fetch::{FetchHost, ScriptRequest};
use super::structured_clone;
use super::window::{NativeTask, TimerHandler, WindowScheduler};
use super::{
    PageTree, attach_fetch, attach_profile, illegal_constructor, install_interface,
    install_worker_page, prototype, with_page,
};
use crate::dom_exception;
use crate::webidl::{DomStringConversion, to_dom_string};

const WORKER: &str = "Worker";
const SHARED_WORKER: &str = "SharedWorker";
const WORKER_GLOBAL_SCOPE: &str = "WorkerGlobalScope";
const DEDICATED_WORKER_GLOBAL_SCOPE: &str = "DedicatedWorkerGlobalScope";
const SHARED_WORKER_GLOBAL_SCOPE: &str = "SharedWorkerGlobalScope";
const WORKER_LOCATION: &str = "WorkerLocation";
const WORKER_NAVIGATOR: &str = "WorkerNavigator";

/// Default maximum concurrent live workers per page.
pub const DEFAULT_MAX_WORKERS: usize = 16;
/// Default JS heap limit for each worker agent (16 MiB).
pub const DEFAULT_WORKER_HEAP_LIMIT: usize = 16 * 1024 * 1024;
/// Default VM step limit per turn for each worker agent.
pub const DEFAULT_WORKER_STEP_LIMIT: u64 = 2_000_000;
/// Maximum queued messages per worker direction.
const MAX_WORKER_MESSAGES: usize = 4_096;
/// Maximum scripts passed to a single `importScripts(...)` call.
const MAX_IMPORT_SCRIPTS: usize = 64;
/// Maximum timers scheduled in a single worker.
const MAX_WORKER_TIMERS: usize = 1_024;

/// Configurable resource limits for workers spawned by a page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorkerLimits {
    /// Maximum concurrent active workers for this page.
    pub max_workers: usize,
    /// Heap byte budget for each worker [`Agent`].
    pub heap_limit_bytes: usize,
    /// VM step budget per worker execution turn.
    pub step_limit: u64,
}

impl Default for WorkerLimits {
    fn default() -> Self {
        Self {
            max_workers: DEFAULT_MAX_WORKERS,
            heap_limit_bytes: DEFAULT_WORKER_HEAP_LIMIT,
            step_limit: DEFAULT_WORKER_STEP_LIMIT,
        }
    }
}

/// Worker script type (`classic` vs `module`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum WorkerScriptType {
    #[default]
    Classic,
    Module,
}

/// Which global scope kind a worker agent hosts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WorkerKind {
    Dedicated,
    Shared,
    Service,
}

/// A serialized message waiting to cross between parent page and worker agent.
pub(super) struct CrossAgentMessage {
    pub(super) value: Serialized,
    pub(super) transferred: Vec<Transferred>,
}

/// A worker uncaught exception to be reported as an `ErrorEvent` on the parent.
#[derive(Clone, Debug)]
struct WorkerErrorInfo {
    message: String,
    filename: String,
}

/// Minimal empty `PageTree` used by worker agents so `fetch`, `wasm`, `idb`,
/// `caches`, `streams`, `messaging`, and `structuredClone` share `Page`.
#[derive(Debug)]
pub(super) struct WorkerPageTree {
    doc: RefCell<Document>,
}

impl WorkerPageTree {
    pub(super) fn new() -> Rc<Self> {
        Rc::new(Self {
            doc: RefCell::new(
                Document::new(rustic_dom::DocumentLimits::default())
                    .expect("empty worker document fits default limits"),
            ),
        })
    }
}

impl PageTree for WorkerPageTree {
    fn read(&self) -> Option<std::cell::Ref<'_, Document>> {
        self.doc.try_borrow().ok()
    }

    fn write(&self) -> Option<std::cell::RefMut<'_, Document>> {
        self.doc.try_borrow_mut().ok()
    }
}

/// Deterministic timer & native-task scheduler for a worker `Agent`.
#[derive(Debug, Default)]
pub(super) struct WorkerScheduler {
    next_id: Cell<i32>,
    timers: RefCell<Vec<WorkerTimer>>,
    native_tasks: RefCell<VecDeque<(NativeTask, Value, HostRoot)>>,
    clock_ms: Cell<u64>,
}

struct WorkerTimer {
    id: i32,
    due_ms: u64,
    interval_ms: Option<u64>,
    callback: Value,
    args: Vec<Value>,
    _roots: Vec<HostRoot>,
    source: Option<String>,
}

impl std::fmt::Debug for WorkerTimer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerTimer")
            .field("id", &self.id)
            .field("due_ms", &self.due_ms)
            .finish()
    }
}

impl WindowScheduler for WorkerScheduler {
    fn set_timer(
        &self,
        agent: &mut Agent,
        handler: TimerHandler<'_>,
        delay: Duration,
        repeat: bool,
    ) -> JsResult<i32> {
        let mut timers = self.timers.borrow_mut();
        if timers.len() >= MAX_WORKER_TIMERS {
            return agent.type_error("worker timer limit exceeded");
        }
        let id = self.next_id.get().wrapping_add(1).max(1);
        self.next_id.set(id);
        let delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
        let due_ms = self.clock_ms.get().saturating_add(delay_ms);
        let interval_ms = repeat.then_some(delay_ms.max(1));
        match handler {
            TimerHandler::Function(cb, args) => {
                let mut roots = Vec::with_capacity(args.len() + 1);
                roots.push(agent.root(cb)?);
                for &arg in args {
                    roots.push(agent.root(arg)?);
                }
                timers.push(WorkerTimer {
                    id,
                    due_ms,
                    interval_ms,
                    callback: cb,
                    args: args.to_vec(),
                    _roots: roots,
                    source: None,
                });
            }
            TimerHandler::Source(sid) => {
                let src = String::from_utf16_lossy(&agent.heap.string(sid).to_units());
                timers.push(WorkerTimer {
                    id,
                    due_ms,
                    interval_ms,
                    callback: Value::UNDEFINED,
                    args: Vec::new(),
                    _roots: Vec::new(),
                    source: Some(src),
                });
            }
        }
        Ok(id)
    }

    fn clear_timer(&self, _agent: &mut Agent, id: i32) -> JsResult<()> {
        self.timers.borrow_mut().retain(|t| t.id != id);
        Ok(())
    }

    fn request_frame(&self, agent: &mut Agent, _callback: Value) -> JsResult<u32> {
        agent.type_error("requestAnimationFrame is not available in workers")
    }

    fn cancel_frame(&self, _agent: &mut Agent, _id: u32) -> JsResult<()> {
        Ok(())
    }

    fn queue_task(&self, agent: &mut Agent, run: NativeTask, datum: Value) -> JsResult<()> {
        let root = agent.root(datum)?;
        self.native_tasks.borrow_mut().push_back((run, datum, root));
        Ok(())
    }
}

impl WorkerScheduler {
    /// Drain all queued native tasks and due timers in `agent`.
    pub(super) fn pump(&self, agent: &mut Agent, advance_ms: u64) -> JsResult<usize> {
        let mut ran = 0usize;
        self.clock_ms
            .set(self.clock_ms.get().saturating_add(advance_ms));
        let now = self.clock_ms.get();

        // Drain native tasks first.
        for _ in 0..256 {
            let next = self.native_tasks.borrow_mut().pop_front();
            let Some((func, datum, _root)) = next else {
                break;
            };
            func(agent, datum)?;
            let _ = agent.run_jobs();
            ran += 1;
        }

        // Fire due timers.
        let mut due = Vec::new();
        {
            let mut timers = self.timers.borrow_mut();
            let mut i = 0;
            while i < timers.len() {
                if timers[i].due_ms <= now {
                    due.push(timers.remove(i));
                } else {
                    i += 1;
                }
            }
        }
        for timer in due {
            if let Some(src) = &timer.source {
                let _ = agent.evaluate(src);
            } else if agent.is_callable(timer.callback) {
                let _ = agent.call(timer.callback, Value::UNDEFINED, &timer.args);
            }
            let _ = agent.run_jobs();
            ran += 1;
            if let Some(interval) = timer.interval_ms {
                let mut t = timer;
                t.due_ms = now.saturating_add(interval);
                self.timers.borrow_mut().push(t);
            }
        }
        Ok(ran)
    }
}

/// Shared communication channel between a worker agent and its parent page.
#[derive(Default)]
pub(super) struct WorkerBridge {
    /// Messages posted from worker `self.postMessage` to parent `Worker`.
    to_parent: RefCell<VecDeque<CrossAgentMessage>>,
    /// Uncaught errors in worker to fire on parent `Worker.onerror`.
    errors_to_parent: RefCell<VecDeque<WorkerErrorInfo>>,
    /// Whether the worker called `self.close()`.
    closed: Cell<bool>,
    /// Pre-resolved `blob:` URL bytes from the parent page.
    parent_blobs: RefCell<HashMap<String, Vec<u8>>>,
    /// Worker script URL and type.
    script_url: RefCell<String>,
    script_type: Cell<WorkerScriptType>,
}

impl std::fmt::Debug for WorkerBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerBridge")
            .field("closed", &self.closed.get())
            .field("script_url", &self.script_url.borrow())
            .finish()
    }
}

/// Live dedicated worker instance owned by a page.
struct DedicatedWorkerInstance {
    agent: Agent,
    scheduler: Rc<WorkerScheduler>,
    bridge: Rc<WorkerBridge>,
    inbox: VecDeque<CrossAgentMessage>,
    terminated: bool,
}

/// Shared worker port bridge (one per client connected to a `SharedWorker`).
struct SharedPortBridge {
    /// Port object on the parent side (in parent `Agent`).
    parent_port_obj: ObjectId,
    /// Port object on the worker side (in worker `Agent`).
    worker_port_obj: Option<ObjectId>,
    /// Messages queued from parent -> worker on this port.
    to_worker: Rc<RefCell<VecDeque<CrossAgentMessage>>>,
    /// Messages queued from worker -> parent on this port.
    to_parent: Rc<RefCell<VecDeque<CrossAgentMessage>>>,
    /// Whether `connect` has been fired on the shared worker for this port.
    connect_fired: bool,
}

/// Live shared worker instance keyed by `(origin, script_url, name)`.
struct SharedWorkerInstance {
    agent: Agent,
    scheduler: Rc<WorkerScheduler>,
    bridge: Rc<WorkerBridge>,
    ports: Vec<SharedPortBridge>,
    terminated: bool,
}

type SharedWorkerKey = (String, String, String);
type SharedWorkerMap = HashMap<SharedWorkerKey, Rc<RefCell<SharedWorkerInstance>>>;

/// Per-page state for `Worker` and `SharedWorker` instances and worker-side hooks.
pub(super) struct WorkersState {
    limits: Cell<WorkerLimits>,
    dedicated: RefCell<HashMap<ObjectId, DedicatedWorkerInstance>>,
    /// Keyed by `(origin, script_url, name)`.
    shared: RefCell<SharedWorkerMap>,
    /// Maps a `SharedWorker` JS wrapper to its `port` JS object.
    shared_ports: RefCell<HashMap<ObjectId, Value>>,
    /// Maps a parent-side bridged port `ObjectId` -> outgoing queue to worker.
    port_outboxes: RefCell<HashMap<ObjectId, Rc<RefCell<VecDeque<CrossAgentMessage>>>>>,
    /// Event handler properties (`onmessage`, `onerror`, `onmessageerror`, `onconnect`).
    handlers: RefCell<HashMap<(ObjectId, &'static str), Value>>,
    /// Populated ONLY inside a worker `Agent` (pointing to its own bridge).
    self_bridge: RefCell<Option<Rc<WorkerBridge>>>,
    /// Worker-side port outboxes (worker port `ObjectId` -> outgoing queue to parent).
    worker_port_outboxes: RefCell<HashMap<ObjectId, Rc<RefCell<VecDeque<CrossAgentMessage>>>>>,
}

impl Default for WorkersState {
    fn default() -> Self {
        Self {
            limits: Cell::new(WorkerLimits::default()),
            dedicated: RefCell::new(HashMap::new()),
            shared: RefCell::new(HashMap::new()),
            shared_ports: RefCell::new(HashMap::new()),
            port_outboxes: RefCell::new(HashMap::new()),
            handlers: RefCell::new(HashMap::new()),
            self_bridge: RefCell::new(None),
            worker_port_outboxes: RefCell::new(HashMap::new()),
        }
    }
}

impl std::fmt::Debug for WorkersState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkersState")
            .field("dedicated_count", &self.dedicated.borrow().len())
            .field("shared_count", &self.shared.borrow().len())
            .finish()
    }
}

/// Install `Worker` and `SharedWorker` constructors on a Window/Page realm.
pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        WORKER,
        Some(events::TARGET),
        construct_worker,
        1,
        &[],
        |agent, proto| {
            define_method(agent, proto, "postMessage", worker_post_message, 1)?;
            define_method(agent, proto, "terminate", worker_terminate, 0)?;
            define_handler_prop(agent, proto, "onmessage", get_onmessage, set_onmessage)?;
            define_handler_prop(
                agent,
                proto,
                "onmessageerror",
                get_onmessageerror,
                set_onmessageerror,
            )?;
            define_handler_prop(agent, proto, "onerror", get_onerror, set_onerror)
        },
    )?;

    install_interface(
        agent,
        SHARED_WORKER,
        Some(events::TARGET),
        construct_shared_worker,
        1,
        &[("port", "get port", shared_worker_port)],
        |agent, proto| define_handler_prop(agent, proto, "onerror", get_onerror, set_onerror),
    )?;

    // Install lightweight `SharedWorkerPort` helper prototype for cross-agent ports.
    install_interface(
        agent,
        "WorkerPort",
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "postMessage", bridged_port_post_message, 1)?;
            define_method(agent, proto, "start", bridged_port_start, 0)?;
            define_method(agent, proto, "close", bridged_port_close, 0)?;
            define_handler_prop(agent, proto, "onmessage", get_onmessage, set_onmessage)?;
            define_handler_prop(
                agent,
                proto,
                "onmessageerror",
                get_onmessageerror,
                set_onmessageerror,
            )
        },
    )
}

/// Configure worker limits on a page.
pub fn set_worker_limits(agent: &mut Agent, limits: WorkerLimits) -> JsResult<()> {
    with_page(agent, |_, page| {
        page.workers.limits.set(limits);
        Ok(())
    })
}

/// Terminate all live workers on a page (for unload teardown).
pub fn terminate_all_workers(agent: &mut Agent) -> JsResult<()> {
    with_page(agent, |_, page| {
        for w in page.workers.dedicated.borrow_mut().values_mut() {
            w.terminated = true;
            w.inbox.clear();
        }
        page.workers.dedicated.borrow_mut().clear();
        for sw in page.workers.shared.borrow_mut().values() {
            let mut inst = sw.borrow_mut();
            inst.terminated = true;
            inst.ports.clear();
        }
        page.workers.shared.borrow_mut().clear();
        Ok(())
    })
}

/// Return the number of currently active (non-terminated) dedicated + shared workers.
pub fn live_worker_count(agent: &mut Agent) -> JsResult<usize> {
    with_page(agent, |_, page| {
        let ded = page
            .workers
            .dedicated
            .borrow()
            .values()
            .filter(|w| !w.terminated && !w.bridge.closed.get())
            .count();
        let sh = page
            .workers
            .shared
            .borrow()
            .values()
            .filter(|sw| {
                let s = sw.borrow();
                !s.terminated && !s.bridge.closed.get()
            })
            .count();
        Ok(ded + sh)
    })
}

/// Deterministic host pump for all live workers and shared workers attached to `agent`.
/// Delivers messages in both directions, drains worker microtasks and due timers,
/// reports worker errors, and tears down closed workers. Returns total events processed.
pub fn pump_workers(agent: &mut Agent) -> JsResult<usize> {
    pump_workers_with_time(agent, 0)
}

/// Like [`pump_workers`], advancing each worker's timer clock by `advance_ms`.
pub fn pump_workers_with_time(agent: &mut Agent, advance_ms: u64) -> JsResult<usize> {
    let mut processed = 0usize;

    // 1. Pump dedicated workers.
    let worker_ids: Vec<ObjectId> = with_page(agent, |_, page| {
        Ok(page.workers.dedicated.borrow().keys().copied().collect())
    })?;

    for wid in worker_ids {
        let mut to_parent_msgs = Vec::new();
        let mut to_parent_errs = Vec::new();
        let mut should_remove = false;

        with_page(agent, |_, page| {
            let mut map = page.workers.dedicated.borrow_mut();
            let Some(inst) = map.get_mut(&wid) else {
                return Ok(());
            };
            if inst.terminated {
                should_remove = true;
                return Ok(());
            }

            // Deliver parent -> worker messages.
            while let Some(msg) = inst.inbox.pop_front() {
                if inst.terminated || inst.bridge.closed.get() {
                    break;
                }
                let global = inst.agent.intrinsics.global;
                match structured_clone::deserialize_with_transfer(
                    &mut inst.agent,
                    &msg.value,
                    msg.transferred,
                ) {
                    Ok((data, ports)) => {
                        let ev = make_worker_message_event(&mut inst.agent, data, &ports)?;
                        let _ = dispatch_worker_event(
                            &mut inst.agent,
                            Value::object(global),
                            "message",
                            ev,
                        );
                    }
                    Err(_) => {
                        let ev = events::state_event(&mut inst.agent, "messageerror", false)?;
                        let _ = dispatch_worker_event(
                            &mut inst.agent,
                            Value::object(global),
                            "messageerror",
                            ev,
                        );
                    }
                }
                let _ = inst.agent.run_jobs();
                processed += 1;
            }

            // Pump worker timers & microtasks.
            if !inst.bridge.closed.get() {
                let _ = inst.scheduler.pump(&mut inst.agent, advance_ms);
                let _ = inst.agent.run_jobs();
            }

            // Collect worker -> parent messages & errors.
            while let Some(m) = inst.bridge.to_parent.borrow_mut().pop_front() {
                to_parent_msgs.push(m);
            }
            while let Some(e) = inst.bridge.errors_to_parent.borrow_mut().pop_front() {
                to_parent_errs.push(e);
            }

            if inst.bridge.closed.get() {
                inst.terminated = true;
                should_remove = true;
            }
            Ok(())
        })?;

        // Deliver worker -> parent messages in the parent agent.
        for msg in to_parent_msgs {
            match structured_clone::deserialize_with_transfer(agent, &msg.value, msg.transferred) {
                Ok((data, ports)) => {
                    let ev = make_worker_message_event(agent, data, &ports)?;
                    let _ = dispatch_worker_event(agent, Value::object(wid), "message", ev);
                }
                Err(_) => {
                    let ev = events::state_event(agent, "messageerror", false)?;
                    let _ = dispatch_worker_event(agent, Value::object(wid), "messageerror", ev);
                }
            }
            processed += 1;
        }

        // Deliver worker -> parent errors.
        for err in to_parent_errs {
            let ev = make_error_event(agent, &err.message, &err.filename)?;
            let _ = dispatch_worker_event(agent, Value::object(wid), "error", ev);
            processed += 1;
        }

        if should_remove {
            with_page(agent, |_, page| {
                page.workers.dedicated.borrow_mut().remove(&wid);
                Ok(())
            })?;
        }
    }

    // 2. Pump shared workers.
    let shared_list: Vec<Rc<RefCell<SharedWorkerInstance>>> = with_page(agent, |_, page| {
        Ok(page.workers.shared.borrow().values().cloned().collect())
    })?;

    for sw_rc in shared_list {
        let mut parent_deliveries: Vec<(ObjectId, CrossAgentMessage)> = Vec::new();
        {
            let mut inst = sw_rc.borrow_mut();
            if inst.terminated || inst.bridge.closed.get() {
                continue;
            }
            let global = inst.agent.intrinsics.global;

            // Fire `connect` for any newly attached ports.
            let port_count = inst.ports.len();
            for idx in 0..port_count {
                if !inst.ports[idx].connect_fired {
                    inst.ports[idx].connect_fired = true;
                    let to_parent = Rc::clone(&inst.ports[idx].to_parent);
                    let w_port = create_bridged_port(&mut inst.agent, to_parent, true)?;
                    let w_port_id = w_port.as_object().expect("bridged port object");
                    let _ = inst.agent.root(w_port);
                    inst.ports[idx].worker_port_obj = Some(w_port_id);
                    let ev = make_connect_event(&mut inst.agent, w_port)?;
                    let _ = dispatch_worker_event(
                        &mut inst.agent,
                        Value::object(global),
                        "connect",
                        ev,
                    );
                    let _ = inst.agent.run_jobs();
                    processed += 1;
                }
            }

            // Deliver parent -> worker messages on each port.
            for idx in 0..inst.ports.len() {
                let Some(w_port_id) = inst.ports[idx].worker_port_obj else {
                    continue;
                };
                let pending: Vec<CrossAgentMessage> =
                    inst.ports[idx].to_worker.borrow_mut().drain(..).collect();
                for msg in pending {
                    if let Ok((data, ports)) = structured_clone::deserialize_with_transfer(
                        &mut inst.agent,
                        &msg.value,
                        msg.transferred,
                    ) {
                        let ev = make_worker_message_event(&mut inst.agent, data, &ports)?;
                        let _ = dispatch_worker_event(
                            &mut inst.agent,
                            Value::object(w_port_id),
                            "message",
                            ev,
                        );
                        let _ = inst.agent.run_jobs();
                        processed += 1;
                    }
                }
            }

            let sw_scheduler = Rc::clone(&inst.scheduler);
            let _ = sw_scheduler.pump(&mut inst.agent, advance_ms);
            let _ = inst.agent.run_jobs();

            // Collect worker -> parent port messages.
            for p in &inst.ports {
                let mut q = p.to_parent.borrow_mut();
                while let Some(m) = q.pop_front() {
                    parent_deliveries.push((p.parent_port_obj, m));
                }
            }
        }

        for (parent_port_id, msg) in parent_deliveries {
            if let Ok((data, ports)) =
                structured_clone::deserialize_with_transfer(agent, &msg.value, msg.transferred)
            {
                let ev = make_worker_message_event(agent, data, &ports)?;
                let _ = dispatch_worker_event(agent, Value::object(parent_port_id), "message", ev);
                processed += 1;
            }
        }
    }

    let _ = agent.run_jobs();
    Ok(processed)
}

// ---------------------------------------------------------------------------
// Worker & SharedWorker constructors
// ---------------------------------------------------------------------------

fn construct_worker(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return agent.type_error("new Worker() requires a script URL");
    }
    let raw_url = to_lossy(agent, args[0])?;
    let (script_type, name) = parse_worker_options(agent, args.get(1).copied())?;

    // Check bounded worker limit.
    let (limits, current_count) = with_page(agent, |_, page| {
        let count = page
            .workers
            .dedicated
            .borrow()
            .values()
            .filter(|w| !w.terminated)
            .count();
        Ok((page.workers.limits.get(), count))
    })?;
    if current_count >= limits.max_workers {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "QuotaExceededError",
            "maximum number of active workers reached",
        )?));
    }

    let (resolved_url, fetch_host, profile_pair, blobs_snapshot) =
        gather_parent_context(agent, &raw_url)?;

    let (mut worker_agent, scheduler, bridge) = match spawn_worker_agent(
        WorkerKind::Dedicated,
        &resolved_url,
        &name,
        script_type,
        limits,
        fetch_host.clone(),
        profile_pair,
        blobs_snapshot.clone(),
    ) {
        Ok(tuple) => tuple,
        Err(msg) => return agent.type_error(&msg),
    };

    // Fetch and evaluate the worker script.
    let script_result = fetch_script_text(&resolved_url, fetch_host.as_deref(), &blobs_snapshot);
    match script_result {
        Ok(source) => {
            if let Err(err_msg) = evaluate_worker_script(
                &mut worker_agent,
                &resolved_url,
                &source,
                script_type,
                fetch_host.as_deref(),
                &blobs_snapshot,
            ) {
                bridge
                    .errors_to_parent
                    .borrow_mut()
                    .push_back(WorkerErrorInfo {
                        message: err_msg,
                        filename: resolved_url,
                    });
            }
            let _ = worker_agent.run_jobs();
        }
        Err(err_msg) => {
            bridge
                .errors_to_parent
                .borrow_mut()
                .push_back(WorkerErrorInfo {
                    message: err_msg,
                    filename: resolved_url,
                });
        }
    }

    let proto = prototype(agent, WORKER)?;
    let obj = agent.new_object_with(Some(proto))?;
    let val = Value::object(obj);
    events::register_target(agent, val)?;

    with_page(agent, |_, page| {
        page.workers.dedicated.borrow_mut().insert(
            obj,
            DedicatedWorkerInstance {
                agent: worker_agent,
                scheduler,
                bridge,
                inbox: VecDeque::new(),
                terminated: false,
            },
        );
        Ok(val)
    })
}

fn construct_shared_worker(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return agent.type_error("new SharedWorker() requires a script URL");
    }
    let raw_url = to_lossy(agent, args[0])?;
    let (script_type, name) = if let Some(arg1) = args.get(1).copied() {
        if arg1.as_string().is_some() {
            (WorkerScriptType::Classic, to_lossy(agent, arg1)?)
        } else {
            parse_worker_options(agent, Some(arg1))?
        }
    } else {
        (WorkerScriptType::Classic, String::new())
    };

    let (resolved_url, fetch_host, profile_pair, blobs_snapshot) =
        gather_parent_context(agent, &raw_url)?;
    let origin = Url::parse(&resolved_url, None)
        .map(|u| u.origin().serialize())
        .unwrap_or_else(|_| "null".to_owned());
    let key = (origin, resolved_url.clone(), name.clone());

    let existing = with_page(agent, |_, page| {
        Ok(page.workers.shared.borrow().get(&key).cloned())
    })?;

    let sw_rc = if let Some(rc) = existing {
        rc
    } else {
        let (limits, current_count) = with_page(agent, |_, page| {
            let count = page.workers.shared.borrow().len();
            Ok((page.workers.limits.get(), count))
        })?;
        if current_count >= limits.max_workers {
            return Err(Abrupt::Throw(dom_exception::new(
                agent,
                "QuotaExceededError",
                "maximum number of active shared workers reached",
            )?));
        }

        let (mut worker_agent, scheduler, bridge) = match spawn_worker_agent(
            WorkerKind::Shared,
            &resolved_url,
            &name,
            script_type,
            limits,
            fetch_host.clone(),
            profile_pair,
            blobs_snapshot.clone(),
        ) {
            Ok(tuple) => tuple,
            Err(msg) => return agent.type_error(&msg),
        };

        if let Ok(source) = fetch_script_text(&resolved_url, fetch_host.as_deref(), &blobs_snapshot)
        {
            let _ = evaluate_worker_script(
                &mut worker_agent,
                &resolved_url,
                &source,
                script_type,
                fetch_host.as_deref(),
                &blobs_snapshot,
            );
            let _ = worker_agent.run_jobs();
        }

        let rc = Rc::new(RefCell::new(SharedWorkerInstance {
            agent: worker_agent,
            scheduler,
            bridge,
            ports: Vec::new(),
            terminated: false,
        }));
        with_page(agent, |_, page| {
            page.workers.shared.borrow_mut().insert(key, Rc::clone(&rc));
            Ok(())
        })?;
        rc
    };

    let to_worker = Rc::new(RefCell::new(VecDeque::new()));
    let to_parent = Rc::new(RefCell::new(VecDeque::new()));
    let parent_port = create_bridged_port(agent, Rc::clone(&to_worker), false)?;
    let parent_port_obj = parent_port.as_object().expect("bridged port object");
    let _ = agent.root(parent_port);

    sw_rc.borrow_mut().ports.push(SharedPortBridge {
        parent_port_obj,
        worker_port_obj: None,
        to_worker,
        to_parent,
        connect_fired: false,
    });

    let proto = prototype(agent, SHARED_WORKER)?;
    let obj = agent.new_object_with(Some(proto))?;
    let val = Value::object(obj);
    events::register_target(agent, val)?;
    with_page(agent, |_, page| {
        page.workers
            .shared_ports
            .borrow_mut()
            .insert(obj, parent_port);
        Ok(val)
    })
}

fn shared_worker_port(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a SharedWorker receiver");
    };
    with_page(agent, |agent, page| {
        page.workers
            .shared_ports
            .borrow()
            .get(&obj)
            .copied()
            .ok_or_else(|| {
                agent
                    .type_error::<()>("expected a SharedWorker receiver")
                    .unwrap_err()
            })
    })
}

fn worker_post_message(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(wid) = this.as_object() else {
        return agent.type_error("expected a Worker receiver");
    };
    let message = args.first().copied().unwrap_or(Value::UNDEFINED);
    let transfer = parse_transfer_list(agent, args.get(1).copied())?;
    let serialized = structured_clone::serialize_with_transfer(agent, message, &transfer)?;
    with_page(agent, |_, page| {
        let mut map = page.workers.dedicated.borrow_mut();
        if let Some(inst) = map.get_mut(&wid) {
            if !inst.terminated
                && !inst.bridge.closed.get()
                && inst.inbox.len() < MAX_WORKER_MESSAGES
            {
                inst.inbox.push_back(CrossAgentMessage {
                    value: serialized.value,
                    transferred: serialized.transferred,
                });
            }
        }
        Ok(Value::UNDEFINED)
    })
}

fn worker_terminate(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(wid) = this.as_object() else {
        return agent.type_error("expected a Worker receiver");
    };
    with_page(agent, |_, page| {
        if let Some(inst) = page.workers.dedicated.borrow_mut().get_mut(&wid) {
            inst.terminated = true;
            inst.inbox.clear();
        }
        Ok(Value::UNDEFINED)
    })
}

// ---------------------------------------------------------------------------
// Bridged MessagePort (for SharedWorker.port <-> SharedWorkerGlobalScope)
// ---------------------------------------------------------------------------

fn create_bridged_port(
    agent: &mut Agent,
    outbox: Rc<RefCell<VecDeque<CrossAgentMessage>>>,
    in_worker: bool,
) -> JsResult<Value> {
    let proto = prototype(agent, "WorkerPort")?;
    let obj = agent.new_object_with(Some(proto))?;
    let val = Value::object(obj);
    events::register_target(agent, val)?;
    with_page(agent, |_, page| {
        if in_worker {
            page.workers
                .worker_port_outboxes
                .borrow_mut()
                .insert(obj, outbox);
        } else {
            page.workers.port_outboxes.borrow_mut().insert(obj, outbox);
        }
        Ok(val)
    })
}

fn bridged_port_post_message(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(pid) = this.as_object() else {
        return agent.type_error("expected a MessagePort receiver");
    };
    let message = args.first().copied().unwrap_or(Value::UNDEFINED);
    let transfer = parse_transfer_list(agent, args.get(1).copied())?;
    let serialized = structured_clone::serialize_with_transfer(agent, message, &transfer)?;
    let outbox = with_page(agent, |_, page| {
        Ok(page
            .workers
            .port_outboxes
            .borrow()
            .get(&pid)
            .cloned()
            .or_else(|| {
                page.workers
                    .worker_port_outboxes
                    .borrow()
                    .get(&pid)
                    .cloned()
            }))
    })?;
    if let Some(q) = outbox {
        let mut guard = q.borrow_mut();
        if guard.len() < MAX_WORKER_MESSAGES {
            guard.push_back(CrossAgentMessage {
                value: serialized.value,
                transferred: serialized.transferred,
            });
        }
    }
    Ok(Value::UNDEFINED)
}

fn bridged_port_start(_agent: &mut Agent, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::UNDEFINED)
}

fn bridged_port_close(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    if let Some(pid) = this.as_object() {
        let _ = with_page(agent, |_, page| {
            page.workers.port_outboxes.borrow_mut().remove(&pid);
            page.workers.worker_port_outboxes.borrow_mut().remove(&pid);
            Ok(())
        });
    }
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// Isolated Worker Agent Spawner (shared by Worker, SharedWorker, ServiceWorker)
// ---------------------------------------------------------------------------

#[allow(
    clippy::too_many_arguments,
    reason = "worker agent initialization context"
)]
pub(super) fn spawn_worker_agent(
    kind: WorkerKind,
    script_url: &str,
    name: &str,
    script_type: WorkerScriptType,
    limits: WorkerLimits,
    fetch_host: Option<Rc<dyn FetchHost>>,
    profile_pair: Option<(Rc<RefCell<Profile>>, StorageKey)>,
    blobs_snapshot: HashMap<String, Vec<u8>>,
) -> Result<(Agent, Rc<WorkerScheduler>, Rc<WorkerBridge>), String> {
    let mut worker_agent = Agent::with_heap_limit(limits.heap_limit_bytes)
        .map_err(|_| "worker agent out of memory".to_owned())?;
    let init_res: JsResult<(Rc<WorkerScheduler>, Rc<WorkerBridge>)> = (|| {
        dom_exception::install(&mut worker_agent)?;

        let scheduler = Rc::new(WorkerScheduler::default());
        let scheduler_dyn: Rc<dyn WindowScheduler> =
            Rc::clone(&scheduler) as Rc<dyn WindowScheduler>;
        let tree = WorkerPageTree::new();
        install_worker_page(&mut worker_agent, tree, scheduler_dyn)?;

        if let Some(host) = fetch_host {
            attach_fetch(&mut worker_agent, host)?;
        }
        if let Some((profile, key)) = profile_pair {
            attach_profile(&mut worker_agent, profile, key)?;
        }

        let bridge = Rc::new(WorkerBridge {
            to_parent: RefCell::new(VecDeque::new()),
            errors_to_parent: RefCell::new(VecDeque::new()),
            closed: Cell::new(false),
            parent_blobs: RefCell::new(blobs_snapshot),
            script_url: RefCell::new(script_url.to_owned()),
            script_type: Cell::new(script_type),
        });
        with_page(&mut worker_agent, |_, page| {
            *page.workers.self_bridge.borrow_mut() = Some(Rc::clone(&bridge));
            Ok(())
        })?;

        install_worker_global_scope(&mut worker_agent, kind, script_url, name)?;
        Ok((scheduler, bridge))
    })();

    match init_res {
        Ok((scheduler, bridge)) => Ok((worker_agent, scheduler, bridge)),
        Err(Abrupt::Throw(val)) => {
            let msg = worker_agent
                .to_string(val)
                .map(|s| String::from_utf16_lossy(&worker_agent.heap.string(s).to_units()))
                .unwrap_or_else(|_| format!("{val:?}"));
            Err(format!("worker init failed: {msg}"))
        }
        Err(other) => Err(format!("worker init failed: {other:?}")),
    }
}

fn install_worker_global_scope(
    agent: &mut Agent,
    kind: WorkerKind,
    script_url: &str,
    name: &str,
) -> JsResult<()> {
    install_worker_location(agent, script_url)?;
    install_worker_navigator(agent)?;

    install_interface(
        agent,
        WORKER_GLOBAL_SCOPE,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "importScripts", worker_import_scripts, 0)?;
            define_handler_prop(agent, proto, "onerror", get_onerror, set_onerror)
        },
    )?;

    let scope_name = match kind {
        WorkerKind::Dedicated => {
            install_interface(
                agent,
                DEDICATED_WORKER_GLOBAL_SCOPE,
                Some(WORKER_GLOBAL_SCOPE),
                illegal_constructor,
                0,
                &[],
                |agent, proto| {
                    define_method(agent, proto, "postMessage", self_post_message, 1)?;
                    define_method(agent, proto, "close", self_close, 0)?;
                    define_handler_prop(agent, proto, "onmessage", get_onmessage, set_onmessage)?;
                    define_handler_prop(
                        agent,
                        proto,
                        "onmessageerror",
                        get_onmessageerror,
                        set_onmessageerror,
                    )
                },
            )?;
            DEDICATED_WORKER_GLOBAL_SCOPE
        }
        WorkerKind::Shared => {
            install_interface(
                agent,
                SHARED_WORKER_GLOBAL_SCOPE,
                Some(WORKER_GLOBAL_SCOPE),
                illegal_constructor,
                0,
                &[],
                |agent, proto| {
                    define_method(agent, proto, "close", self_close, 0)?;
                    define_handler_prop(agent, proto, "onconnect", get_onconnect, set_onconnect)
                },
            )?;
            SHARED_WORKER_GLOBAL_SCOPE
        }
        WorkerKind::Service => WORKER_GLOBAL_SCOPE,
    };

    let global = agent.intrinsics.global;
    let scope_proto = prototype(agent, scope_name)?;
    agent.set_prototype_of(global, Some(scope_proto))?;
    events::register_target(agent, Value::object(global))?;

    let self_k = agent.heap.key("self")?;
    agent.define_property_or_throw(
        global,
        self_k,
        PropertyDescriptor::data_with(Value::object(global), true, true, true),
    )?;
    let name_k = agent.heap.key("name")?;
    let name_v = agent.string(name)?;
    agent.define_property_or_throw(
        global,
        name_k,
        PropertyDescriptor::data_with(name_v, false, true, true),
    )?;

    Ok(())
}

fn install_worker_location(agent: &mut Agent, script_url: &str) -> JsResult<()> {
    install_interface(
        agent,
        WORKER_LOCATION,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| define_method(agent, proto, "toString", location_to_string, 0),
    )?;
    let proto = prototype(agent, WORKER_LOCATION)?;
    let loc = agent.new_object_with(Some(proto))?;
    let parsed = Url::parse(script_url, None).ok();
    let href = parsed
        .as_ref()
        .map(|u| u.serialize())
        .unwrap_or_else(|| script_url.to_owned());
    let origin = parsed
        .as_ref()
        .map(|u| u.origin().serialize())
        .unwrap_or_else(|| "null".to_owned());
    let protocol = parsed
        .as_ref()
        .map(|u| format!("{}:", u.scheme()))
        .unwrap_or_default();
    let hostname = parsed
        .as_ref()
        .and_then(|u| u.host().map(rustic_url::Host::serialize))
        .unwrap_or_default();
    let port = parsed
        .as_ref()
        .and_then(|u| u.port().map(|p| p.to_string()))
        .unwrap_or_default();
    let host = if port.is_empty() {
        hostname.clone()
    } else {
        format!("{hostname}:{port}")
    };
    let pathname = parsed
        .as_ref()
        .map(Url::pathname)
        .unwrap_or_else(|| "/".to_owned());
    let search = parsed
        .as_ref()
        .and_then(|u| u.query().map(|q| format!("?{q}")))
        .unwrap_or_default();
    let hash = parsed
        .as_ref()
        .and_then(|u| u.fragment().map(|f| format!("#{f}")))
        .unwrap_or_default();

    for (k, v) in [
        ("href", href),
        ("origin", origin),
        ("protocol", protocol),
        ("host", host),
        ("hostname", hostname),
        ("port", port),
        ("pathname", pathname),
        ("search", search),
        ("hash", hash),
    ] {
        let key = agent.heap.key(k)?;
        let val = agent.string(&v)?;
        agent.create_data_property_or_throw(loc, key, val)?;
    }

    let global = agent.intrinsics.global;
    let loc_k = agent.heap.key("location")?;
    agent.define_property_or_throw(
        global,
        loc_k,
        PropertyDescriptor::data_with(Value::object(loc), false, true, true),
    )
}

fn location_to_string(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.string("");
    };
    let k = agent.heap.key("href")?;
    agent.get(obj, k)
}

fn install_worker_navigator(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        WORKER_NAVIGATOR,
        None,
        illegal_constructor,
        0,
        &[],
        |_, _| Ok(()),
    )?;
    let proto = prototype(agent, WORKER_NAVIGATOR)?;
    let nav = agent.new_object_with(Some(proto))?;
    let ua_k = agent.heap.key("userAgent")?;
    let ua_v = agent.string(rustic_net::fetch::default_user_agent())?;
    agent.create_data_property_or_throw(nav, ua_k, ua_v)?;
    let hc_k = agent.heap.key("hardwareConcurrency")?;
    agent.create_data_property_or_throw(nav, hc_k, Value::number(4.0))?;
    let ol_k = agent.heap.key("onLine")?;
    agent.create_data_property_or_throw(nav, ol_k, Value::TRUE)?;
    let lang_k = agent.heap.key("language")?;
    let lang_v = agent.string("en-US")?;
    agent.create_data_property_or_throw(nav, lang_k, lang_v)?;

    // Install `navigator.storage` (StorageManager) on WorkerNavigator too.
    super::service_worker::install_storage_manager_on(agent, nav)?;

    let global = agent.intrinsics.global;
    let nav_k = agent.heap.key("navigator")?;
    agent.define_property_or_throw(
        global,
        nav_k,
        PropertyDescriptor::data_with(Value::object(nav), false, true, true),
    )
}

fn self_post_message(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let message = args.first().copied().unwrap_or(Value::UNDEFINED);
    let transfer = parse_transfer_list(agent, args.get(1).copied())?;
    let serialized = structured_clone::serialize_with_transfer(agent, message, &transfer)?;
    let bridge = with_page(agent, |_, page| {
        Ok(page.workers.self_bridge.borrow().clone())
    })?;
    if let Some(b) = bridge {
        if !b.closed.get() {
            let mut q = b.to_parent.borrow_mut();
            if q.len() < MAX_WORKER_MESSAGES {
                q.push_back(CrossAgentMessage {
                    value: serialized.value,
                    transferred: serialized.transferred,
                });
            }
        }
    }
    Ok(Value::UNDEFINED)
}

fn self_close(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let bridge = with_page(agent, |_, page| {
        Ok(page.workers.self_bridge.borrow().clone())
    })?;
    if let Some(b) = bridge {
        b.closed.set(true);
    }
    Ok(Value::UNDEFINED)
}

fn worker_import_scripts(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    if args.len() > MAX_IMPORT_SCRIPTS {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "NetworkError",
            "too many scripts in importScripts",
        )?));
    }
    let bridge = with_page(agent, |_, page| {
        Ok(page.workers.self_bridge.borrow().clone())
    })?;
    let Some(bridge) = bridge else {
        return agent.type_error("importScripts is only available in workers");
    };
    if bridge.script_type.get() == WorkerScriptType::Module {
        return agent.type_error("importScripts() is not allowed in module workers");
    }

    let base_url = Url::parse(&bridge.script_url.borrow(), None).ok();
    let fetch_host = with_page(agent, |_, page| Ok(page.fetch.borrow().clone()))?;
    let blobs = bridge.parent_blobs.borrow().clone();

    // Resolve and fetch all scripts before executing any, per HTML §10.2.5.
    let mut sources = Vec::with_capacity(args.len());
    for &arg in args {
        let raw = to_lossy(agent, arg)?;
        let resolved = match &base_url {
            Some(base) => Url::parse(&raw, Some(base))
                .map(|u| u.serialize())
                .map_err(|_| ()),
            None => Url::parse(&raw, None)
                .map(|u| u.serialize())
                .map_err(|_| ()),
        };
        let Ok(url_str) = resolved else {
            return Err(Abrupt::Throw(dom_exception::new(
                agent,
                "SyntaxError",
                "invalid URL in importScripts",
            )?));
        };
        match fetch_script_text(&url_str, fetch_host.as_deref(), &blobs) {
            Ok(src) => sources.push(src),
            Err(msg) => {
                return Err(Abrupt::Throw(dom_exception::new(
                    agent,
                    "NetworkError",
                    &msg,
                )?));
            }
        }
    }

    let global = agent.intrinsics.global;
    let eval_k = agent.heap.key("eval")?;
    let eval_fn = agent.get(global, eval_k)?;
    for src in sources {
        let src_val = agent.string(&src)?;
        agent.call(eval_fn, Value::UNDEFINED, &[src_val])?;
    }
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// Script fetching & evaluation (classic + module)
// ---------------------------------------------------------------------------

pub(super) type ParentWorkerContext = (
    String,
    Option<Rc<dyn FetchHost>>,
    Option<(Rc<RefCell<Profile>>, StorageKey)>,
    HashMap<String, Vec<u8>>,
);

pub(super) fn gather_parent_context(
    agent: &mut Agent,
    raw_url: &str,
) -> JsResult<ParentWorkerContext> {
    let (fetch_host, profile_pair) = with_page(agent, |_, page| {
        Ok((page.fetch.borrow().clone(), page.profile.borrow().clone()))
    })?;
    let base = fetch_host.as_ref().and_then(|h| h.base_url());
    let resolved = match &base {
        Some(b) => Url::parse(raw_url, Some(b)),
        None => Url::parse(raw_url, None),
    };
    let Ok(url) = resolved else {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "SyntaxError",
            "invalid worker script URL",
        )?));
    };
    // HTML §10.2.5 step 8: worker scripts (other than `data:` and same-agent
    // `blob:` URLs) must be same-origin with the creating document; opaque
    // origins (such as `file:`) are never same-origin with another URL.
    if url.scheme() != "data" && url.scheme() != "blob" {
        let allowed = match &base {
            Some(b) => b.origin().is_same_origin(&url.origin()),
            None => url.scheme() != "file" && !url.origin().is_opaque(),
        };
        if !allowed {
            return Err(Abrupt::Throw(dom_exception::new(
                agent,
                "SecurityError",
                "worker script URL is not same-origin with the document",
            )?));
        }
    }
    let mut blobs_snapshot = HashMap::new();
    if url.scheme() == "blob" {
        if let Some(resp) = super::blob_url::fetch(agent, &url, "GET")? {
            let serialized = url.serialize();
            let key = match serialized.split_once('#') {
                Some((before, _)) => before.to_owned(),
                None => serialized,
            };
            blobs_snapshot.insert(key, resp.body);
        }
    }
    Ok((url.serialize(), fetch_host, profile_pair, blobs_snapshot))
}

pub(super) fn fetch_script_text(
    url_str: &str,
    fetch_host: Option<&dyn FetchHost>,
    blobs: &HashMap<String, Vec<u8>>,
) -> Result<String, String> {
    let url = Url::parse(url_str, None).map_err(|_| "invalid script URL".to_owned())?;
    if url.scheme() == "blob" {
        let key = match url_str.split_once('#') {
            Some((before, _)) => before,
            None => url_str,
        };
        let Some(bytes) = blobs.get(key) else {
            return Err("blob URL not found".to_owned());
        };
        return String::from_utf8(bytes.clone())
            .map_err(|_| "worker script is not valid UTF-8".to_owned());
    }
    if url.scheme() == "data" {
        if let Some((_, rest)) = url_str.split_once(',') {
            return Ok(rest.to_owned());
        }
        return Err("malformed data: URL".to_owned());
    }
    let Some(host) = fetch_host else {
        return Err("network fetch host unavailable for worker script".to_owned());
    };
    let req = ScriptRequest {
        method: "GET".to_owned(),
        url,
        headers: Vec::new(),
        body: None,
        mode: "same-origin".to_owned(),
        credentials: "same-origin".to_owned(),
        redirect: "follow".to_owned(),
        referrer_policy: String::new(),
    };
    let resp = host
        .fetch(req)
        .map_err(|_| "network error fetching worker script".to_owned())?;
    if !(200..300).contains(&resp.status) {
        return Err(format!("HTTP {} fetching worker script", resp.status));
    }
    let bytes = if let Some(reader) = &resp.reader {
        super::fetch::read_script_body(reader.as_ref())
            .map_err(|_| "error reading worker script body".to_owned())?
    } else {
        resp.body
    };
    String::from_utf8(bytes).map_err(|_| "worker script is not valid UTF-8".to_owned())
}

pub(super) fn evaluate_worker_script(
    agent: &mut Agent,
    entry_url: &str,
    source: &str,
    script_type: WorkerScriptType,
    fetch_host: Option<&dyn FetchHost>,
    blobs: &HashMap<String, Vec<u8>>,
) -> Result<(), String> {
    match script_type {
        WorkerScriptType::Classic => agent
            .evaluate(source)
            .map(|_| ())
            .map_err(|e| format!("{e:?}")),
        WorkerScriptType::Module => {
            let limits = GraphLimits::default();
            let entry_key = entry_url.to_owned();
            let entry_src = source.to_owned();
            let graph = ModuleGraph::load(
                entry_key.clone(),
                &limits,
                |referrer: &String, req: &ModuleRequest| -> Result<String, String> {
                    let spec = String::from_utf16_lossy(req.specifier());
                    let base = Url::parse(referrer, None)
                        .map_err(|_| "invalid referrer URL".to_owned())?;
                    Url::parse(&spec, Some(&base))
                        .map(|u| u.serialize())
                        .map_err(|_| format!("cannot resolve module specifier '{spec}'"))
                },
                |key: &String| -> Result<Source, String> {
                    let text = if key == &entry_key {
                        entry_src.clone()
                    } else {
                        fetch_script_text(key, fetch_host, blobs)?
                    };
                    Source::from_str_limited(&text, rustic_js::MAX_SOURCE_UNITS)
                        .map_err(|_| "module source exceeds limit".to_owned())
                },
            )
            .map_err(|e| format!("module load error: {e:?}"))?;

            agent
                .evaluate_module_graph_with_metadata(&graph, &limits, |key: &String| {
                    let k: Vec<u16> = "url".encode_utf16().collect();
                    let v: Vec<u16> = key.encode_utf16().collect();
                    std::iter::once((JsStr::from_units(&k), JsStr::from_units(&v)))
                })
                .map(|_| ())
                .map_err(|e| format!("module eval error: {e:?}"))
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn parse_worker_options(
    agent: &mut Agent,
    arg: Option<Value>,
) -> JsResult<(WorkerScriptType, String)> {
    let mut script_type = WorkerScriptType::Classic;
    let mut name = String::new();
    if let Some(obj) = arg.and_then(Value::as_object) {
        let tk = agent.heap.key("type")?;
        let tv = agent.get(obj, tk)?;
        if tv != Value::UNDEFINED {
            script_type = match to_lossy(agent, tv)?.as_str() {
                "classic" => WorkerScriptType::Classic,
                "module" => WorkerScriptType::Module,
                other => return agent.type_error(&format!("invalid WorkerType: {other}")),
            };
        }
        let nk = agent.heap.key("name")?;
        let nv = agent.get(obj, nk)?;
        if nv != Value::UNDEFINED {
            name = to_lossy(agent, nv)?;
        }
    }
    Ok((script_type, name))
}

fn parse_transfer_list(agent: &mut Agent, arg: Option<Value>) -> JsResult<Vec<Value>> {
    let Some(val) = arg else {
        return Ok(Vec::new());
    };
    if val.is_nullish() {
        return Ok(Vec::new());
    }
    let Some(obj) = val.as_object() else {
        return agent.type_error("postMessage transfer list must be a sequence or options object");
    };
    // Support both `postMessage(msg, [transferables])` and `postMessage(msg, { transfer: [...] })`.
    let transfer_k = agent.heap.key("transfer")?;
    if agent.has_property(obj, transfer_k)? {
        return structured_clone::transfer_option(agent, val);
    }
    let mut list = Vec::new();
    agent.iterate_values(val, |agent, item| {
        if item.as_object().is_none() {
            return agent.type_error("transfer list members must be objects");
        }
        list.push(item);
        Ok(true)
    })?;
    Ok(list)
}

fn make_worker_message_event(
    agent: &mut Agent,
    data: Value,
    transferred: &[Value],
) -> JsResult<Value> {
    let origin = super::fetch::page_origin(agent).unwrap_or_default();
    let port_proto = agent.host_interface_prototype("MessagePort");
    let mut ports = Vec::new();
    for &val in transferred {
        if let (Some(obj), Some(pp)) = (val.as_object(), port_proto) {
            if agent.get_prototype_of(obj).ok().flatten() == Some(pp) {
                ports.push(val);
            }
        }
    }
    message_event(agent, "message", data, &origin, &ports, Value::NULL)
}

fn make_connect_event(agent: &mut Agent, port: Value) -> JsResult<Value> {
    let origin = super::fetch::page_origin(agent).unwrap_or_default();
    message_event(agent, "connect", Value::UNDEFINED, &origin, &[port], port)
}

fn make_error_event(agent: &mut Agent, message: &str, filename: &str) -> JsResult<Value> {
    let ev = events::state_event(agent, "error", true)?;
    if let Some(obj) = ev.as_object() {
        let mk = agent.heap.key("message")?;
        let mv = agent.string(message)?;
        let _ = agent.create_data_property_or_throw(obj, mk, mv);
        let fk = agent.heap.key("filename")?;
        let fv = agent.string(filename)?;
        let _ = agent.create_data_property_or_throw(obj, fk, fv);
    }
    Ok(ev)
}

pub(super) fn dispatch_worker_event(
    agent: &mut Agent,
    target: Value,
    event_type: &'static str,
    event: Value,
) -> JsResult<()> {
    if let Some(obj) = target.as_object() {
        let handler = with_page(agent, |_, page| {
            Ok(page
                .workers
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

fn to_lossy(agent: &mut Agent, value: Value) -> JsResult<String> {
    let s = to_dom_string(agent, value, DomStringConversion::Default)?;
    Ok(String::from_utf16_lossy(s.as_units()))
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

fn get_handler(agent: &mut Agent, this: Value, event_type: &'static str) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return Ok(Value::NULL);
    };
    with_page(agent, |_, page| {
        Ok(page
            .workers
            .handlers
            .borrow()
            .get(&(obj, event_type))
            .copied()
            .unwrap_or(Value::NULL))
    })
}

fn set_handler(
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
            page.workers
                .handlers
                .borrow_mut()
                .insert((obj, event_type), val);
        } else {
            page.workers
                .handlers
                .borrow_mut()
                .remove(&(obj, event_type));
        }
        Ok(Value::UNDEFINED)
    })
}

fn get_onmessage(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    get_handler(agent, this, "message")
}
fn set_onmessage(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    set_handler(agent, this, args, "message")
}
fn get_onmessageerror(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    get_handler(agent, this, "messageerror")
}
fn set_onmessageerror(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    set_handler(agent, this, args, "messageerror")
}
fn get_onerror(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    get_handler(agent, this, "error")
}
fn set_onerror(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    set_handler(agent, this, args, "error")
}
fn get_onconnect(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    get_handler(agent, this, "connect")
}
fn set_onconnect(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    set_handler(agent, this, args, "connect")
}
