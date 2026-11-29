//! WHATWG Streams Standard: readable, writable and transform streams,
//! readers, writers, controllers, byte streams and queuing strategies.
//!
//! Every stream object is a branded host object whose native state sits in
//! a `RefCell` traced by the collector. State is borrowed only between
//! calls into script: an operation that resolves a promise, calls an
//! underlying source or reads a strategy first drops its borrow, so
//! reentrant page code always sees consistent state.
//!
//! Algorithms an underlying source, sink or transformer supplies are kept
//! as the dictionary and its method ([`Algorithm::Method`]); internal ones
//! (tee, pipes, transform stream sides, Fetch bodies) are native functions
//! with one traced datum ([`Algorithm::Native`]).

use std::cell::RefCell;
use std::rc::Rc;

use rustic_js::runtime::{
    Abrupt, Agent, JsResult, NativeFn, ObjectId, PropertyDescriptor, PropertyKey, Value,
};

use super::events::{define_method, with_root};
use super::{install_interface, prototype};

mod byte;
mod pipe;
mod readable;
mod strategy;
mod transform;
mod writable;

pub(super) use readable::{
    ReadableSource, error_readable, new_readable_from_source, readable_is_disturbed,
    readable_is_locked, readable_is_readable,
};

/// State that reports the JS values it holds to the collector.
pub(super) trait Trace: 'static {
    fn trace(&self, visit: &mut dyn FnMut(Value));
}

fn trace_cell<T: Trace>(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    if let Some(cell) = state.downcast_ref::<RefCell<T>>() {
        cell.borrow().trace(visit);
    }
}

/// Allocate a branded stream object holding `state`.
pub(super) fn new_object<T: Trace>(
    agent: &mut Agent,
    brand: &'static str,
    prototype: ObjectId,
    state: T,
) -> JsResult<Value> {
    let object = agent.new_traced_host_state(
        brand,
        prototype,
        RefCell::new(state),
        0,
        Some(trace_cell::<T>),
    )?;
    Ok(Value::object(object))
}

/// Allocate a branded stream object with the interface's own prototype.
pub(super) fn new_branded<T: Trace>(
    agent: &mut Agent,
    brand: &'static str,
    state: T,
) -> JsResult<Value> {
    let prototype = prototype(agent, brand)?;
    new_object(agent, brand, prototype, state)
}

/// The state of a branded object, if `value` is one.
pub(super) fn find<T: Trace>(
    agent: &Agent,
    value: Value,
    brand: &'static str,
) -> Option<Rc<RefCell<T>>> {
    agent.host_state(value.as_object()?, brand)
}

/// The state of a branded receiver, or a `TypeError`.
pub(super) fn this<T: Trace>(
    agent: &mut Agent,
    value: Value,
    brand: &'static str,
) -> JsResult<Rc<RefCell<T>>> {
    match find(agent, value, brand) {
        Some(state) => Ok(state),
        None => agent.type_error(&format!("expected a {brand}")),
    }
}

pub(super) fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).copied().unwrap_or(Value::UNDEFINED)
}

/// A promise-returning algorithm of a controller.
#[derive(Clone, Copy, Debug)]
pub(super) enum Algorithm {
    /// Always "a promise resolved with undefined".
    Noop,
    /// `method` called on the underlying source, sink or transformer.
    Method { target: Value, method: Value },
    /// A native step: `run(agent, data, args)` returns a promise value or
    /// throws.
    Native { run: NativeFn, data: Value },
}

impl Algorithm {
    pub(super) fn trace(&self, visit: &mut dyn FnMut(Value)) {
        match *self {
            Algorithm::Noop => {}
            Algorithm::Method { target, method } => {
                visit(target);
                visit(method);
            }
            Algorithm::Native { data, .. } => visit(data),
        }
    }

    /// Run the algorithm; a thrown exception becomes a rejected promise.
    pub(super) fn call(self, agent: &mut Agent, args: &[Value]) -> JsResult<ObjectId> {
        let (result, native) = match self {
            Algorithm::Noop => (Ok(Value::UNDEFINED), true),
            Algorithm::Method { target, method } => (agent.call(method, target, args), false),
            Algorithm::Native { run, data } => (run(agent, data, args), true),
        };
        match result {
            // Native algorithms already return promises, which pass
            // through unchanged. A callback result is resolved into a new
            // promise, adopting a returned thenable a job later, as the
            // reference implementation and the WPT timing tests expect.
            Ok(value) if native => agent.promise_from_value(value),
            Ok(value) => agent.promise_resolved_with(value),
            Err(Abrupt::Throw(error)) => agent.promise_rejected_with(error),
            Err(other) => Err(other),
        }
    }
}

/// Read a member of a dictionary that may be `undefined` or `null`.
pub(super) fn member(agent: &mut Agent, dictionary: Value, name: &str) -> JsResult<Value> {
    let Some(object) = dictionary.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let key = agent.heap.key(name)?;
    agent.get(object, key)
}

/// Convert a dictionary argument: `undefined` and `null` are empty, other
/// non-objects are a `TypeError`.
pub(super) fn dictionary(agent: &mut Agent, value: Value, what: &str) -> JsResult<Value> {
    if value.is_nullish() || value.as_object().is_some() {
        Ok(value)
    } else {
        agent.type_error(&format!("{what} must be an object"))
    }
}

/// Read a callback member: `undefined` or a callable, otherwise a
/// `TypeError`.
pub(super) fn callback_member(agent: &mut Agent, dictionary: Value, name: &str) -> JsResult<Value> {
    let value = member(agent, dictionary, name)?;
    if value == Value::UNDEFINED || agent.is_callable(value) {
        Ok(value)
    } else {
        agent.type_error(&format!("{name} must be a function"))
    }
}

/// An algorithm from an optional dictionary method.
pub(super) fn method_algorithm(target: Value, method: Value) -> Algorithm {
    if method == Value::UNDEFINED {
        Algorithm::Noop
    } else {
        Algorithm::Method { target, method }
    }
}

/// A new pending promise.
pub(super) fn new_promise(agent: &mut Agent) -> JsResult<Value> {
    agent.new_host_promise().map(Value::object)
}

pub(super) fn resolved(agent: &mut Agent, value: Value) -> JsResult<Value> {
    agent.promise_resolved_with(value).map(Value::object)
}

pub(super) fn rejected(agent: &mut Agent, reason: Value) -> JsResult<Value> {
    agent.promise_rejected_with(reason).map(Value::object)
}

pub(super) fn resolve(agent: &mut Agent, promise: Value, value: Value) -> JsResult<()> {
    match promise.as_object() {
        Some(promise) => agent.resolve_host_promise(promise, value),
        None => Ok(()),
    }
}

pub(super) fn reject(agent: &mut Agent, promise: Value, reason: Value) {
    if let Some(promise) = promise.as_object() {
        agent.reject_host_promise(promise, reason);
    }
}

pub(super) fn mark_handled(agent: &mut Agent, promise: Value) {
    if let Some(promise) = promise.as_object() {
        agent.set_promise_handled(promise);
    }
}

/// "Upon fulfillment / rejection of `promise`": native reactions sharing
/// the captured values (read with [`Agent::host_capture`]). A handler of
/// `None` passes the settlement through to nothing.
pub(super) fn upon(
    agent: &mut Agent,
    promise: Value,
    on_fulfilled: Option<NativeFn>,
    on_rejected: Option<NativeFn>,
    captures: &[Value],
) -> JsResult<()> {
    let Some(promise) = promise.as_object() else {
        return Ok(());
    };
    let fulfilled = match on_fulfilled {
        Some(run) => Value::object(agent.new_host_closure(run, "", 1, captures)?),
        None => Value::UNDEFINED,
    };
    let rejected = match on_rejected {
        Some(run) => Value::object(agent.new_host_closure(run, "", 1, captures)?),
        None => Value::UNDEFINED,
    };
    agent.upon_host_promise(promise, fulfilled, rejected)
}

/// "Transforming `promise`": the derived promise settles with what the
/// handlers return, or with the settlement passed through.
pub(super) fn transform(
    agent: &mut Agent,
    promise: Value,
    on_fulfilled: Option<NativeFn>,
    on_rejected: Option<NativeFn>,
    captures: &[Value],
) -> JsResult<Value> {
    let Some(promise) = promise.as_object() else {
        return agent.type_error("expected a promise");
    };
    let fulfilled = match on_fulfilled {
        Some(run) => Value::object(agent.new_host_closure(run, "", 1, captures)?),
        None => Value::UNDEFINED,
    };
    let rejected = match on_rejected {
        Some(run) => Value::object(agent.new_host_closure(run, "", 1, captures)?),
        None => Value::UNDEFINED,
    };
    agent
        .then_host_promise(promise, fulfilled, rejected)
        .map(Value::object)
}

/// `CreateIterResultObject(value, done)`.
pub(super) fn iter_result(agent: &mut Agent, value: Value, done: bool) -> JsResult<Value> {
    let result = agent.new_object()?;
    let value_key = PropertyKey::String(agent.names.value);
    let done_key = PropertyKey::String(agent.names.done);
    agent.create_data_property_or_throw(result, value_key, value)?;
    agent.create_data_property_or_throw(result, done_key, Value::boolean(done))?;
    Ok(Value::object(result))
}

/// A `TypeError` object (not thrown) with `message`.
pub(super) fn type_error_value(agent: &mut Agent, message: &str) -> JsResult<Value> {
    agent.new_error(rustic_js::runtime::ErrorKind::TypeError, message)
}

/// A `RangeError` thrown with `message`.
pub(super) fn range_error<T>(agent: &mut Agent, message: &str) -> JsResult<T> {
    Err(agent.throw(rustic_js::runtime::ErrorKind::RangeError, message))
}

/// Define a static method on the interface object of `interface`.
pub(super) fn define_static(
    agent: &mut Agent,
    interface: &'static str,
    name: &str,
    behavior: NativeFn,
    length: u32,
) -> JsResult<()> {
    let prototype = prototype(agent, interface)?;
    let key = PropertyKey::String(agent.names.constructor);
    let Some(constructor) = agent.get(prototype, key)?.as_object() else {
        return agent.type_error("interface object is missing");
    };
    define_method(agent, constructor, name, behavior, length)
}

/// Define a read-only data property (used for `highWaterMark` defaults).
pub(super) fn define_value(
    agent: &mut Agent,
    object: ObjectId,
    name: &str,
    value: Value,
) -> JsResult<()> {
    let key = agent.heap.key(name)?;
    agent.define_property_or_throw(
        object,
        key,
        PropertyDescriptor::data_with(value, true, true, true),
    )
}

/// Install every Streams interface in the current realm.
pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    strategy::install(agent)?;
    readable::install(agent)?;
    byte::install(agent)?;
    writable::install(agent)?;
    transform::install(agent)?;
    Ok(())
}

/// Shared by interfaces whose constructor is never callable from script.
pub(super) fn install_plain(
    agent: &mut Agent,
    interface: &'static str,
    constructor: NativeFn,
    length: u32,
    attributes: &[(&str, &str, NativeFn)],
    methods: &[(&str, NativeFn, u32)],
) -> JsResult<()> {
    install_interface(
        agent,
        interface,
        None,
        constructor,
        length,
        attributes,
        |agent, proto| {
            for &(name, behavior, length) in methods {
                define_method(agent, proto, name, behavior, length)?;
            }
            Ok(())
        },
    )
}

/// Keep `value` rooted while `operation` runs.
pub(super) fn rooted<T>(
    agent: &mut Agent,
    value: Value,
    operation: impl FnOnce(&mut Agent) -> JsResult<T>,
) -> JsResult<T> {
    with_root(agent, value, operation)
}

/// A queue entry: a chunk and its strategy size (Streams "queue-with-sizes").
#[derive(Clone, Copy, Debug)]
pub(super) struct Sized {
    pub(super) value: Value,
    pub(super) size: f64,
}

/// `EnqueueValueWithSize` after the caller validated `size`.
pub(super) fn is_valid_size(size: f64) -> bool {
    size.is_finite() && size >= 0.0
}

/// The total of a queue, clamped at zero against rounding (`DequeueValue`).
pub(super) fn subtract_size(total: f64, size: f64) -> f64 {
    (total - size).max(0.0)
}
