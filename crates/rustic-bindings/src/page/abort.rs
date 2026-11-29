//! DOM Standard §3.1–3.2: `AbortController` and `AbortSignal`.
//!
//! A signal is an event target with native state: whether it is aborted,
//! its reason, the abort algorithms that native callers (Streams `pipeTo`,
//! the writable stream controller) add, and for a dependent signal made by
//! `AbortSignal.any()` its sources. A source keeps its dependents strongly;
//! an aborted signal drops its dependents and algorithms, so the strong
//! references end with the first abort (TD-242).

use std::cell::RefCell;
use std::rc::Rc;

use rustic_js::runtime::{Agent, JsResult, NativeFn, Value};

use super::events::{
    define_method, fire_plain_at_object, install_named_handlers, register_target, with_root,
};
use super::{illegal_constructor, install_interface, prototype};
use crate::dom_exception;

const CONTROLLER: &str = "AbortController";
const SIGNAL: &str = "AbortSignal";

/// A native abort algorithm: `run(agent, data, [])`.
#[derive(Clone, Copy)]
pub(super) struct Algorithm {
    pub(super) run: NativeFn,
    pub(super) data: Value,
}

struct SignalState {
    aborted: bool,
    reason: Value,
    algorithms: Vec<(u32, Algorithm)>,
    next_algorithm: u32,
    sources: Vec<Value>,
    dependents: Vec<Value>,
    dependent: bool,
}

type Signal = RefCell<SignalState>;

fn trace_signal(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    let Some(state) = state.downcast_ref::<Signal>() else {
        return;
    };
    let state = state.borrow();
    visit(state.reason);
    for (_, algorithm) in &state.algorithms {
        visit(algorithm.data);
    }
    for &value in state.sources.iter().chain(&state.dependents) {
        visit(value);
    }
}

fn trace_controller(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    if let Some(signal) = state.downcast_ref::<Value>() {
        visit(*signal);
    }
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        SIGNAL,
        Some(super::events::TARGET),
        illegal_constructor,
        0,
        &[
            ("aborted", "get aborted", aborted),
            ("reason", "get reason", reason),
        ],
        |agent, proto| {
            define_method(agent, proto, "throwIfAborted", throw_if_aborted, 0)?;
            install_named_handlers(agent, proto, &["abort"])
        },
    )?;
    let signal_prototype = prototype(agent, SIGNAL)?;
    let key = agent.heap.key("constructor")?;
    let constructor = agent.get(signal_prototype, key)?;
    if let Some(constructor) = constructor.as_object() {
        define_method(agent, constructor, "abort", static_abort, 0)?;
        define_method(agent, constructor, "any", static_any, 1)?;
        define_method(agent, constructor, "timeout", static_timeout, 1)?;
    }
    install_interface(
        agent,
        CONTROLLER,
        None,
        construct_controller,
        0,
        &[("signal", "get signal", controller_signal)],
        |agent, proto| define_method(agent, proto, "abort", controller_abort, 0),
    )
}

/// Create a new, unaborted `AbortSignal` in the current realm.
pub(super) fn new_signal(agent: &mut Agent) -> JsResult<Value> {
    let prototype = prototype(agent, SIGNAL)?;
    let object = agent.new_traced_host_state(
        SIGNAL,
        prototype,
        RefCell::new(SignalState {
            aborted: false,
            reason: Value::UNDEFINED,
            algorithms: Vec::new(),
            next_algorithm: 0,
            sources: Vec::new(),
            dependents: Vec::new(),
            dependent: false,
        }),
        0,
        Some(trace_signal),
    )?;
    let value = Value::object(object);
    with_root(agent, value, |agent| register_target(agent, value))?;
    Ok(value)
}

fn find(agent: &Agent, value: Value) -> Option<Rc<Signal>> {
    agent.host_state(value.as_object()?, SIGNAL)
}

fn state(agent: &mut Agent, value: Value) -> JsResult<Rc<Signal>> {
    match find(agent, value) {
        Some(state) => Ok(state),
        None => agent.type_error("expected an AbortSignal"),
    }
}

/// Whether `value` is an `AbortSignal`.
pub(super) fn is_signal(agent: &Agent, value: Value) -> bool {
    find(agent, value).is_some()
}

/// The signal's aborted flag and reason.
pub(super) fn status(agent: &Agent, signal: Value) -> Option<(bool, Value)> {
    let state = find(agent, signal)?;
    let state = state.borrow();
    Some((state.aborted, state.reason))
}

/// Add an abort algorithm; returns a handle for [`remove_algorithm`]. An
/// aborted signal ignores the addition.
pub(super) fn add_algorithm(
    agent: &mut Agent,
    signal: Value,
    algorithm: Algorithm,
) -> JsResult<u32> {
    let state = state(agent, signal)?;
    let mut state = state.borrow_mut();
    if state.aborted {
        return Ok(u32::MAX);
    }
    let id = state.next_algorithm;
    state.next_algorithm = state.next_algorithm.wrapping_add(1);
    state
        .algorithms
        .try_reserve(1)
        .map_err(|_| rustic_js::runtime::Abrupt::OutOfMemory)?;
    state.algorithms.push((id, algorithm));
    Ok(id)
}

/// Remove an abort algorithm added by [`add_algorithm`].
pub(super) fn remove_algorithm(agent: &Agent, signal: Value, id: u32) {
    if let Some(state) = find(agent, signal) {
        state
            .borrow_mut()
            .algorithms
            .retain(|(entry, _)| *entry != id);
    }
}

fn default_reason(agent: &mut Agent, name: &str, message: &str) -> JsResult<Value> {
    dom_exception::new(agent, name, message)
}

/// DOM "signal abort": set the reason, abort dependents, run the
/// algorithms and fire `abort` at each signal.
pub(super) fn signal_abort(agent: &mut Agent, signal: Value, reason: Value) -> JsResult<()> {
    let signal_state = state(agent, signal)?;
    if signal_state.borrow().aborted {
        return Ok(());
    }
    let reason = if reason == Value::UNDEFINED {
        default_reason(agent, "AbortError", "signal is aborted without reason")?
    } else {
        reason
    };
    let mut to_run = Vec::new();
    {
        let mut state = signal_state.borrow_mut();
        state.aborted = true;
        state.reason = reason;
        to_run.push(signal);
    }
    let dependents = std::mem::take(&mut signal_state.borrow_mut().dependents);
    for dependent in dependents {
        let Some(dependent_state) = find(agent, dependent) else {
            continue;
        };
        let mut dependent_state = dependent_state.borrow_mut();
        if !dependent_state.aborted {
            dependent_state.aborted = true;
            dependent_state.reason = reason;
            to_run.push(dependent);
        }
    }
    let holder = super::events::PrivateArray::new(agent, &to_run)?;
    with_root(agent, holder.value(), |agent| {
        for &target in &to_run {
            run_abort_steps(agent, target)?;
        }
        Ok(())
    })
}

fn run_abort_steps(agent: &mut Agent, signal: Value) -> JsResult<()> {
    let Some(signal_state) = find(agent, signal) else {
        return Ok(());
    };
    let algorithms = std::mem::take(&mut signal_state.borrow_mut().algorithms);
    signal_state.borrow_mut().sources.clear();
    let data: Vec<Value> = algorithms.iter().map(|(_, a)| a.data).collect();
    let holder = super::events::PrivateArray::new(agent, &data)?;
    with_root(agent, holder.value(), |agent| {
        for (_, algorithm) in algorithms {
            (algorithm.run)(agent, algorithm.data, &[])?;
        }
        Ok(())
    })?;
    fire_plain_at_object(agent, signal, "abort", 0).map(drop)
}

fn aborted(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(state(agent, this)?.borrow().aborted))
}

fn reason(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(state(agent, this)?.borrow().reason)
}

fn throw_if_aborted(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = state(agent, this)?;
    let state = state.borrow();
    if state.aborted {
        return Err(rustic_js::runtime::Abrupt::Throw(state.reason));
    }
    Ok(Value::UNDEFINED)
}

fn static_abort(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let signal = new_signal(agent)?;
    let reason = args.first().copied().unwrap_or(Value::UNDEFINED);
    let reason = if reason == Value::UNDEFINED {
        with_root(agent, signal, |agent| {
            default_reason(agent, "AbortError", "signal is aborted without reason")
        })?
    } else {
        reason
    };
    let state = state(agent, signal)?;
    let mut state = state.borrow_mut();
    state.aborted = true;
    state.reason = reason;
    Ok(signal)
}

fn static_timeout(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let milliseconds = args.first().copied().unwrap_or(Value::UNDEFINED);
    let milliseconds = crate::webidl::to_unsigned_long_long_enforce(agent, milliseconds)?;
    let signal = new_signal(agent)?;
    with_root(agent, signal, |agent| {
        let callback = agent.new_host_closure(timeout_fired, "", 0, &[signal])?;
        super::window::schedule_native_timeout(agent, Value::object(callback), milliseconds)?;
        Ok(signal)
    })
}

fn timeout_fired(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let signal = agent.host_capture(0);
    let reason = default_reason(agent, "TimeoutError", "signal timed out")?;
    signal_abort(agent, signal, reason)?;
    Ok(Value::UNDEFINED)
}

fn static_any(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let input = args.first().copied().unwrap_or(Value::UNDEFINED);
    let mut signals = Vec::new();
    agent.iterate_values(input, |agent, value| {
        if !is_signal(agent, value) {
            return agent.type_error("AbortSignal.any() expects AbortSignal objects");
        }
        signals
            .try_reserve(1)
            .map_err(|_| rustic_js::runtime::Abrupt::OutOfMemory)?;
        signals.push(value);
        Ok(true)
    })?;
    let holder = super::events::PrivateArray::new(agent, &signals)?;
    with_root(agent, holder.value(), |agent| {
        create_dependent(agent, &signals)
    })
}

/// DOM "create a dependent abort signal".
pub(super) fn create_dependent(agent: &mut Agent, signals: &[Value]) -> JsResult<Value> {
    let result = new_signal(agent)?;
    for &signal in signals {
        if let Some((true, reason)) = status(agent, signal) {
            let state = state(agent, result)?;
            let mut state = state.borrow_mut();
            state.aborted = true;
            state.reason = reason;
            return Ok(result);
        }
    }
    let result_value = result;
    let result_state = state(agent, result)?;
    result_state.borrow_mut().dependent = true;
    for &signal in signals {
        let source_state = state(agent, signal)?;
        let sources = {
            let source = source_state.borrow();
            if source.dependent {
                source.sources.clone()
            } else {
                vec![signal]
            }
        };
        for source in sources {
            let Some(source_state) = find(agent, source) else {
                continue;
            };
            let mut result = result_state.borrow_mut();
            if result.sources.contains(&source) {
                continue;
            }
            result.sources.push(source);
            drop(result);
            source_state.borrow_mut().dependents.push(result_value);
        }
    }
    Ok(result)
}

fn construct_controller(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let Some(target) = agent.new_target() else {
        return agent.type_error("AbortController requires construction");
    };
    let prototype = agent.host_prototype_from_new_target(CONTROLLER, target)?;
    let signal = new_signal(agent)?;
    with_root(agent, signal, |agent| {
        let object = agent.new_traced_host_state(
            CONTROLLER,
            prototype,
            signal,
            0,
            Some(trace_controller),
        )?;
        Ok(Value::object(object))
    })
}

fn controller_state(agent: &mut Agent, this: Value) -> JsResult<Value> {
    match this
        .as_object()
        .and_then(|object| agent.host_state::<Value>(object, CONTROLLER))
    {
        Some(signal) => Ok(*signal),
        None => agent.type_error("expected an AbortController"),
    }
}

fn controller_signal(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    controller_state(agent, this)
}

fn controller_abort(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let signal = controller_state(agent, this)?;
    let reason = args.first().copied().unwrap_or(Value::UNDEFINED);
    signal_abort(agent, signal, reason)?;
    Ok(Value::UNDEFINED)
}
