//! Byte compilation on a helper thread, settled by a Window task (TD-200).
//!
//! `WebAssembly.compile()` and `instantiate()` from bytes snapshot their
//! input on the agent, then decode and validate it on a bounded helper
//! thread while script keeps running. A Window task collects the result,
//! builds the module wrapper and settles the promise, so the agent never
//! decodes these bytes itself. Without an event loop, or when no helper
//! slot or thread is available, compilation stays in a promise job.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::JoinHandle;

use super::*;

const COMPILE_TASK: &str = "WebAssembly compile task";

/// Helper threads compiling at once in this process. A further request
/// compiles in a promise job on its agent.
const MAX_HELPERS: usize = 4;

/// Task turns that find the helper still running before the next turn waits
/// for it. Each turn is a zero-delay Window timer, so script and other tasks
/// run in between.
const MAX_POLLS: u32 = 256;

static HELPERS: AtomicUsize = AtomicUsize::new(0);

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

/// A helper failure that crosses back to the agent as plain data.
enum Failure {
    Compile(CompileFailure),
    OutOfMemory,
    Cancelled,
}

type Outcome = (Vec<u8>, Result<Metadata, Failure>);

struct Task {
    helper: RefCell<Option<JoinHandle<Outcome>>>,
    polls: Cell<u32>,
}

fn run(bytes: Vec<u8>, options: &Options, token: &CancellationToken) -> Outcome {
    let result = match checked(&bytes, options, token) {
        Ok(parsed) => metadata(&bytes, &parsed, token).map_err(|error| match error {
            Abrupt::Cancelled => Failure::Cancelled,
            _ => Failure::OutOfMemory,
        }),
        Err(error) if error.cancelled() => Err(Failure::Cancelled),
        Err(error) => Err(Failure::Compile(error)),
    };
    (bytes, result)
}

/// Start compiling `bytes` on a helper thread and return its promise, or
/// give the input back when this agent must compile it in a promise job.
pub(super) fn start(
    agent: &mut Agent,
    bytes: Vec<u8>,
    options: Options,
) -> JsResult<Result<Value, (Vec<u8>, Options)>> {
    let scheduled = with_page(agent, |_, page| Ok(page.scheduler.is_some()))?;
    let Some(slot) = scheduled.then(Slot::reserve).flatten() else {
        return Ok(Err((bytes, options)));
    };
    require_compilation(agent)?;
    let length = bytes.len();
    // The agent pays for the work and holds the helper's scratch until the
    // task collects the result, as if it decoded the bytes itself.
    agent.spend_native_work((length as u64).div_ceil(64).max(1))?;
    let footprint = bytes.capacity() + compilation_scratch(length) + options.footprint();
    let token = agent.cancellation().unwrap_or_default();
    let promise = agent.new_host_promise()?;
    with_root(agent, Value::object(promise), |agent| {
        let task = Task {
            helper: RefCell::new(None),
            polls: Cell::new(0),
        };
        let context = agent.new_host_state(
            COMPILE_TASK,
            agent.intrinsics.object_prototype,
            task,
            footprint,
        )?;
        let context = Value::object(context);
        with_root(agent, context, |agent| {
            let spawned = std::thread::Builder::new()
                .name("rustic-wasm-compile".into())
                .spawn(move || {
                    let _slot = slot;
                    run(bytes, &options, &token)
                });
            let Ok(helper) = spawned else {
                return Err(compile_error(
                    agent,
                    "WebAssembly compilation could not start",
                ));
            };
            let task: Rc<Task> = agent
                .host_state(context.as_object().expect("task object"), COMPILE_TASK)
                .expect("compile task");
            *task.helper.borrow_mut() = Some(helper);
            schedule(agent, context, Value::object(promise))?;
            Ok(Ok(Value::object(promise)))
        })
    })
}

fn schedule(agent: &mut Agent, context: Value, promise: Value) -> JsResult<()> {
    let callback = agent.new_host_closure(collect, "", 0, &[context, promise])?;
    super::super::window::schedule_native_timeout(agent, Value::object(callback), 0)
}

/// The Window task that collects a helper's result and settles the promise.
fn collect(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let context = agent.host_capture(0);
    let promise = agent.host_capture(1);
    let task: Rc<Task> = agent
        .host_state(context.as_object().expect("task object"), COMPILE_TASK)
        .expect("compile task");
    let running = task
        .helper
        .borrow()
        .as_ref()
        .is_some_and(|helper| !helper.is_finished());
    if running && task.polls.get() < MAX_POLLS {
        task.polls.set(task.polls.get() + 1);
        schedule(agent, context, promise)?;
        return Ok(Value::UNDEFINED);
    }
    let Some(helper) = task.helper.borrow_mut().take() else {
        return Ok(Value::UNDEFINED);
    };
    let outcome = match helper.join() {
        Ok((bytes, Ok(details))) => {
            let proto = prototype(agent, MODULE)?;
            new_module(agent, bytes, details, proto)
        }
        Ok((_, Err(Failure::Compile(error)))) => Err(error.throw(agent)),
        Ok((_, Err(Failure::OutOfMemory))) => Err(OutOfMemory.into()),
        Ok((_, Err(Failure::Cancelled))) => Err(Abrupt::Cancelled),
        Err(_) => Err(compile_error(agent, "WebAssembly compilation failed")),
    };
    let promise = promise.as_object().expect("compile promise");
    settle(agent, promise, outcome)?;
    Ok(Value::UNDEFINED)
}
