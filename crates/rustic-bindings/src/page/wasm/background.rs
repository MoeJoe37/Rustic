//! Compilation on helper threads, settled by a networking task (TD-200).
//!
//! `WebAssembly.compile()` and `instantiate()` from bytes snapshot their
//! input on the agent; streaming compilation hands over a response body
//! that can be read off the agent. A bounded helper thread reads, decodes
//! and validates the module while script keeps running, then bumps the
//! host's compilation signal. The host polls finished helpers and queues one
//! task per helper that builds the module wrapper and settles the promise,
//! so the agent neither decodes these bytes nor waits for a helper. Without
//! a signal, or when no helper slot or thread is available, compilation
//! stays on the agent.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::JoinHandle;

use rustic_js::runtime::HostRoot;
use rustic_net::Signal;
use rustic_wasm::StreamingDecoder;

use super::super::fetch::{DetachedBodyReader, MAX_STREAM_CHUNKS, ScriptBodyReader};
use super::*;

const COMPILE_TASK: &str = "WebAssembly compile task";

/// Helper threads compiling at once in this process. A further request
/// compiles on its agent.
const MAX_HELPERS: usize = 4;

static HELPERS: AtomicUsize = AtomicUsize::new(0);

/// Maximum cached live WeakRef handles per page for Wasm GC and exnref
/// identity preservation.
const MAX_CACHED_HANDLES: usize = 65_536;

/// A page's helper compilations that have not been collected yet, together
/// with per-page WeakRef identity caches for host-exposed Wasm GC and
/// `exnref` handles.
#[derive(Debug, Default)]
pub(in crate::page) struct Jobs {
    signal: RefCell<Option<Arc<Signal>>>,
    live: RefCell<Vec<HostRoot>>,
    gc_handles: RefCell<Vec<(rustic_wasm::GcObject, HostRoot)>>,
    exn_handles: RefCell<Vec<(u32, HostRoot)>>,
}

impl Jobs {
    pub(in crate::page) fn attach(&self, signal: Arc<Signal>) {
        *self.signal.borrow_mut() = Some(signal);
    }

    pub(in crate::page) fn pending(&self) -> bool {
        !self.live.borrow().is_empty()
    }

    pub(super) fn get_gc_handle(
        &self,
        agent: &mut Agent,
        target: rustic_wasm::GcObject,
    ) -> Option<Value> {
        lookup_handle(&mut self.gc_handles.borrow_mut(), agent, target)
    }

    pub(super) fn put_gc_handle(
        &self,
        agent: &mut Agent,
        target: rustic_wasm::GcObject,
        wrapper: Value,
    ) -> JsResult<()> {
        insert_handle(&mut self.gc_handles.borrow_mut(), agent, target, wrapper)
    }

    pub(super) fn get_exn_handle(&self, agent: &mut Agent, target: u32) -> Option<Value> {
        lookup_handle(&mut self.exn_handles.borrow_mut(), agent, target)
    }

    pub(super) fn put_exn_handle(
        &self,
        agent: &mut Agent,
        target: u32,
        wrapper: Value,
    ) -> JsResult<()> {
        insert_handle(&mut self.exn_handles.borrow_mut(), agent, target, wrapper)
    }
}

fn lookup_handle<K: Copy + Eq>(
    handles: &mut Vec<(K, HostRoot)>,
    agent: &mut Agent,
    target: K,
) -> Option<Value> {
    let mut found = None;
    handles.retain(|&(key, root)| {
        let live = agent
            .rooted(root)
            .and_then(Value::as_object)
            .map(|weak| agent.weak_ref_deref(weak))
            .filter(|&value| value != Value::UNDEFINED);
        match live {
            Some(value) => {
                if key == target && found.is_none() {
                    found = Some(value);
                }
                true
            }
            None => {
                agent.unroot(root);
                false
            }
        }
    });
    found
}

fn insert_handle<K: Copy + Eq>(
    handles: &mut Vec<(K, HostRoot)>,
    agent: &mut Agent,
    target: K,
    wrapper: Value,
) -> JsResult<()> {
    if handles.len() >= MAX_CACHED_HANDLES {
        let _ = lookup_handle(handles, agent, target);
        if handles.len() >= MAX_CACHED_HANDLES {
            return Ok(());
        }
    }
    let weak = agent.new_weak_ref(wrapper)?;
    let root = agent.root(Value::object(weak))?;
    if handles.try_reserve(1).is_err() {
        agent.unroot(root);
        return Err(OutOfMemory.into());
    }
    handles.push((target, root));
    Ok(())
}

/// One reserved helper slot, released when the helper finishes or is never
/// started.
struct Slot;

impl Slot {
    fn reserve() -> Option<Self> {
        // A losing reservation briefly over-counts and then gives back its
        // claim, so the bound holds under concurrent agents.
        let slot = Self;
        (HELPERS.fetch_add(1, Ordering::AcqRel) < MAX_HELPERS).then_some(slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        HELPERS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// What a helper compiles.
enum Input {
    Bytes(Vec<u8>),
    Stream(Box<dyn DetachedBodyReader>),
}

/// A helper failure that crosses back to the agent as plain data.
enum Failure {
    Compile(CompileFailure),
    Read,
    TooLarge,
    TooManyChunks,
    OutOfMemory,
    Cancelled,
}

type Outcome = (Vec<u8>, Result<Metadata, Failure>);

struct Task {
    helper: RefCell<Option<JoinHandle<Outcome>>>,
    promise: Value,
    /// A streamed body's reader, kept until the task is collected so the
    /// host counts the response as in flight.
    reader: RefCell<Option<Rc<dyn ScriptBodyReader>>>,
}

fn trace_task(state: &dyn std::any::Any, mark: &mut dyn FnMut(Value)) {
    let task = state.downcast_ref::<Task>().expect("compile task");
    mark(task.promise);
}

fn metadata_failure(error: Abrupt) -> Failure {
    match error {
        Abrupt::Cancelled => Failure::Cancelled,
        _ => Failure::OutOfMemory,
    }
}

fn compile_failure(error: CompileFailure) -> Failure {
    if error.cancelled() {
        Failure::Cancelled
    } else {
        Failure::Compile(error)
    }
}

fn run_bytes(bytes: Vec<u8>, options: &Options, token: &CancellationToken) -> Outcome {
    let result = match checked(&bytes, options, token) {
        Ok(parsed) => metadata(&bytes, &parsed, token).map_err(metadata_failure),
        Err(error) => Err(compile_failure(error)),
    };
    (bytes, result)
}

fn run_stream(
    mut reader: Box<dyn DetachedBodyReader>,
    options: &Options,
    token: &CancellationToken,
) -> Outcome {
    let mut decoder = StreamingDecoder::new(decode_limits(), token);
    let mut length = 0usize;
    let mut finished = false;
    for _ in 0..MAX_STREAM_CHUNKS {
        if token.check().is_err() {
            return (Vec::new(), Err(Failure::Cancelled));
        }
        let chunk = match reader.next_chunk() {
            Ok(Some(chunk)) => chunk,
            Ok(None) => {
                finished = true;
                break;
            }
            Err(_) => return (Vec::new(), Err(Failure::Read)),
        };
        if chunk.len() > MAX_BYTES - length {
            return (Vec::new(), Err(Failure::TooLarge));
        }
        length += chunk.len();
        if let Err(error) = decoder.push(&chunk) {
            return (
                Vec::new(),
                Err(compile_failure(CompileFailure::Binary(error))),
            );
        }
    }
    if !finished {
        return (Vec::new(), Err(Failure::TooManyChunks));
    }
    drop(reader);
    match decoder.finish(|bytes, decoded| {
        let parsed = checked_decoded(decoded, options, token).map_err(compile_failure)?;
        metadata(bytes, &parsed, token).map_err(metadata_failure)
    }) {
        Ok((bytes, result)) => (bytes, result),
        Err(error) => (
            Vec::new(),
            Err(compile_failure(CompileFailure::Binary(error))),
        ),
    }
}

/// Start compiling `bytes` on a helper thread and return its promise, or
/// give the input back when this agent must compile it itself.
pub(super) fn start(
    agent: &mut Agent,
    bytes: Vec<u8>,
    options: Options,
) -> JsResult<Result<Value, (Vec<u8>, Options)>> {
    let Some((signal, slot)) = admit(agent)? else {
        return Ok(Err((bytes, options)));
    };
    require_compilation(agent)?;
    let length = bytes.len();
    // The agent pays for the work and holds the helper's scratch until the
    // task collects the result, as if it decoded the bytes itself.
    agent.spend_native_work((length as u64).div_ceil(64).max(1))?;
    let footprint = bytes.capacity() + compilation_scratch(length) + options.footprint();
    spawn(
        agent,
        signal,
        slot,
        Input::Bytes(bytes),
        options,
        footprint,
        None,
    )
    .map(Ok)
}

/// Start compiling a streamed response on a helper thread that reads it,
/// or give the reader back when its body cannot leave the agent.
pub(super) fn start_stream(
    agent: &mut Agent,
    reader: Rc<dyn ScriptBodyReader>,
    options: Rc<Options>,
) -> JsResult<Result<Value, Rc<dyn ScriptBodyReader>>> {
    let Some((signal, slot)) = admit(agent)? else {
        return Ok(Err(reader));
    };
    let Some(detached) = reader.detach() else {
        return Ok(Err(reader));
    };
    require_compilation(agent)?;
    // The length is unknown, so hold the largest admitted input's scratch.
    let footprint = MAX_BYTES + compilation_scratch(MAX_BYTES) + options.footprint();
    let options = (*options).clone();
    spawn(
        agent,
        signal,
        slot,
        Input::Stream(detached),
        options,
        footprint,
        Some(reader),
    )
    .map(Ok)
}

fn admit(agent: &mut Agent) -> JsResult<Option<(Arc<Signal>, Slot)>> {
    let signal = with_page(agent, |_, page| Ok(page.wasm_jobs.signal.borrow().clone()))?;
    Ok(signal.and_then(|signal| Slot::reserve().map(|slot| (signal, slot))))
}

fn spawn(
    agent: &mut Agent,
    signal: Arc<Signal>,
    slot: Slot,
    input: Input,
    options: Options,
    footprint: usize,
    reader: Option<Rc<dyn ScriptBodyReader>>,
) -> JsResult<Value> {
    let token = agent.cancellation().unwrap_or_default();
    let promise = agent.new_host_promise()?;
    with_root(agent, Value::object(promise), |agent| {
        let task = Task {
            helper: RefCell::new(None),
            promise: Value::object(promise),
            reader: RefCell::new(reader),
        };
        let context = Value::object(agent.new_traced_host_state(
            COMPILE_TASK,
            agent.intrinsics.object_prototype,
            task,
            footprint,
            Some(trace_task),
        )?);
        let root = agent.root(context)?;
        let spawned = std::thread::Builder::new()
            .name("rustic-wasm-compile".into())
            .spawn(move || {
                let _slot = slot;
                let outcome = match input {
                    Input::Bytes(bytes) => run_bytes(bytes, &options, &token),
                    Input::Stream(reader) => run_stream(reader, &options, &token),
                };
                signal.notify();
                outcome
            });
        let Ok(helper) = spawned else {
            agent.unroot(root);
            return Err(compile_error(
                agent,
                "WebAssembly compilation could not start",
            ));
        };
        let task: Rc<Task> = agent
            .host_state(context.as_object().expect("task object"), COMPILE_TASK)
            .expect("compile task");
        *task.helper.borrow_mut() = Some(helper);
        let registered = with_page(agent, |_, page| {
            let mut live = page.wasm_jobs.live.borrow_mut();
            live.try_reserve(1).map_err(|_| OutOfMemory)?;
            live.push(root);
            Ok(())
        });
        if let Err(error) = registered {
            agent.unroot(root);
            return Err(error);
        }
        Ok(Value::object(promise))
    })
}

/// Queue the settling task of every finished helper; the number queued.
pub(in crate::page) fn poll_jobs(agent: &mut Agent) -> JsResult<usize> {
    let live = with_page(agent, |_, page| Ok(page.wasm_jobs.live.borrow().clone()))?;
    let mut queued = 0;
    for root in live {
        let Some(context) = agent.rooted(root) else {
            continue;
        };
        let task: Rc<Task> = agent
            .host_state(context.as_object().expect("task object"), COMPILE_TASK)
            .expect("compile task");
        let finished = task
            .helper
            .borrow()
            .as_ref()
            .is_none_or(JoinHandle::is_finished);
        if !finished {
            continue;
        }
        match super::super::window::queue_native_task(agent, collect, context) {
            Ok(true) => {}
            // No event loop: nothing can settle it, so leave it pending.
            Ok(false) => continue,
            // The queue is full: try again on a later poll.
            Err(Abrupt::Throw(_)) => break,
            Err(error) => return Err(error),
        }
        with_page(agent, |_, page| {
            page.wasm_jobs
                .live
                .borrow_mut()
                .retain(|&other| other != root);
            Ok(())
        })?;
        agent.unroot(root);
        queued += 1;
    }
    Ok(queued)
}

/// The networking task that collects a helper's result and settles the
/// promise. The helper has finished, so joining it does not wait.
fn collect(agent: &mut Agent, context: Value) -> JsResult<()> {
    let task: Rc<Task> = agent
        .host_state(context.as_object().expect("task object"), COMPILE_TASK)
        .expect("compile task");
    let Some(helper) = task.helper.borrow_mut().take() else {
        return Ok(());
    };
    let streamed = task.reader.borrow_mut().take().is_some();
    let outcome = match helper.join() {
        Ok((bytes, Ok(details))) => (|| {
            if streamed {
                agent.spend_native_work((bytes.len() as u64).div_ceil(64).max(1))?;
            }
            let proto = prototype(agent, MODULE)?;
            new_module(agent, bytes, details, proto)
        })(),
        Ok((_, Err(Failure::Compile(error)))) => Err(error.throw(agent)),
        Ok((_, Err(Failure::Read))) => Err(agent.throw(
            rustic_js::runtime::ErrorKind::TypeError,
            "Failed to read WebAssembly response",
        )),
        Ok((_, Err(Failure::TooLarge))) => Err(compile_error(
            agent,
            "WebAssembly binary exceeds the input limit",
        )),
        Ok((_, Err(Failure::TooManyChunks))) => Err(compile_error(
            agent,
            "WebAssembly response exceeds the chunk limit",
        )),
        Ok((_, Err(Failure::OutOfMemory))) => Err(OutOfMemory.into()),
        Ok((_, Err(Failure::Cancelled))) => Err(Abrupt::Cancelled),
        Err(_) => Err(compile_error(agent, "WebAssembly compilation failed")),
    };
    let promise = task.promise.as_object().expect("compile promise");
    settle(agent, promise, outcome)
}
