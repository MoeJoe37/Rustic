//! Transform streams (Streams §6): `TransformStream` and its controller.
//! Native transforms (`TextEncoderStream`, `TextDecoderStream`) reuse the
//! same machinery through [`create_native_transform`].

use rustic_js::runtime::{Abrupt, Agent, JsResult, NativeFn, ObjectId, Value};

use super::readable::{self, State as ReadableState};
use super::strategy;
use super::writable::{self, State as WritableState};
use super::{
    Algorithm, Trace, arg, callback_member, find, member, method_algorithm, new_branded,
    new_object, new_promise, reject, rejected, resolve, resolved, this, transform,
    type_error_value, upon,
};

pub(super) const STREAM: &str = "TransformStream";
const CONTROLLER: &str = "TransformStreamDefaultController";

pub(super) struct Stream {
    pub(super) readable: Value,
    pub(super) writable: Value,
    backpressure: Option<bool>,
    backpressure_change: Value,
    controller: Value,
}

impl Trace for Stream {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.readable);
        visit(self.writable);
        visit(self.backpressure_change);
        visit(self.controller);
    }
}

struct Controller {
    stream: Value,
    finish: Value,
    transform: Algorithm,
    flush: Algorithm,
    cancel: Algorithm,
    /// Enqueue the chunk itself when there is no transform method.
    identity: bool,
}

impl Trace for Controller {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.stream);
        visit(self.finish);
        self.transform.trace(visit);
        self.flush.trace(visit);
        self.cancel.trace(visit);
    }
}

type Shared<T> = std::rc::Rc<std::cell::RefCell<T>>;

fn stream_of(agent: &Agent, stream: Value) -> Shared<Stream> {
    find(agent, stream, STREAM).expect("a TransformStream")
}

fn controller_of(agent: &Agent, controller: Value) -> Shared<Controller> {
    find(agent, controller, CONTROLLER).expect("a TransformStreamDefaultController")
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    super::install_plain(
        agent,
        STREAM,
        construct,
        0,
        &[
            ("readable", "get readable", readable_getter),
            ("writable", "get writable", writable_getter),
        ],
        &[],
    )?;
    super::install_plain(
        agent,
        CONTROLLER,
        super::super::illegal_constructor,
        0,
        &[("desiredSize", "get desiredSize", desired_size)],
        &[
            ("enqueue", enqueue_method, 0),
            ("error", error_method, 0),
            ("terminate", terminate_method, 0),
        ],
    )
}

fn construct(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(target) = agent.new_target() else {
        return agent.type_error("TransformStream requires construction");
    };
    let transformer = arg(args, 0);
    if !transformer.is_nullish() && transformer.as_object().is_none() {
        return agent.type_error("the transformer must be an object");
    }
    let writable_strategy = strategy::convert(agent, arg(args, 1))?;
    let readable_strategy = strategy::convert(agent, arg(args, 2))?;
    let transformer = if transformer == Value::UNDEFINED {
        Value::NULL
    } else {
        transformer
    };
    let cancel = callback_member(agent, transformer, "cancel")?;
    let flush = callback_member(agent, transformer, "flush")?;
    let readable_type = member(agent, transformer, "readableType")?;
    let start = callback_member(agent, transformer, "start")?;
    let transform_method = callback_member(agent, transformer, "transform")?;
    let writable_type = member(agent, transformer, "writableType")?;
    if readable_type != Value::UNDEFINED {
        return super::range_error(agent, "readableType must be undefined");
    }
    if writable_type != Value::UNDEFINED {
        return super::range_error(agent, "writableType must be undefined");
    }
    let readable_mark = strategy::high_water_mark(agent, &readable_strategy, 0.0)?;
    let writable_mark = strategy::high_water_mark(agent, &writable_strategy, 1.0)?;
    let prototype = agent.host_prototype_from_new_target(STREAM, target)?;
    let start_promise = new_promise(agent)?;
    super::rooted(agent, start_promise, |agent| {
        let stream = initialize(
            agent,
            Some(prototype),
            start_promise,
            writable_mark,
            writable_strategy.size,
            readable_mark,
            readable_strategy.size,
        )?;
        super::rooted(agent, stream, |agent| {
            let controller = set_up_controller(
                agent,
                stream,
                method_algorithm(transformer, transform_method),
                method_algorithm(transformer, flush),
                method_algorithm(transformer, cancel),
                transform_method == Value::UNDEFINED,
            )?;
            let result = if start == Value::UNDEFINED {
                Value::UNDEFINED
            } else {
                agent.call(start, transformer, &[controller])?
            };
            resolve(agent, start_promise, result)?;
            Ok(stream)
        })
    })
}

/// A transform stream whose transform and flush are native functions of
/// `data`: `transform(agent, data, [chunk, controller])` and
/// `flush(agent, data, [controller])` each return a value or throw.
pub(super) fn create_native_transform(
    agent: &mut Agent,
    transform_step: NativeFn,
    flush_step: NativeFn,
    data: Value,
) -> JsResult<Value> {
    let start_promise = resolved(agent, Value::UNDEFINED)?;
    let stream = initialize(
        agent,
        None,
        start_promise,
        1.0,
        Value::UNDEFINED,
        0.0,
        Value::UNDEFINED,
    )?;
    super::rooted(agent, stream, |agent| {
        set_up_controller(
            agent,
            stream,
            Algorithm::Native {
                run: transform_step,
                data,
            },
            Algorithm::Native {
                run: flush_step,
                data,
            },
            Algorithm::Noop,
            false,
        )?;
        Ok(stream)
    })
}

fn initialize(
    agent: &mut Agent,
    prototype: Option<ObjectId>,
    start_promise: Value,
    writable_mark: f64,
    writable_size: Value,
    readable_mark: f64,
    readable_size: Value,
) -> JsResult<Value> {
    let state = Stream {
        readable: Value::UNDEFINED,
        writable: Value::UNDEFINED,
        backpressure: None,
        backpressure_change: Value::UNDEFINED,
        controller: Value::UNDEFINED,
    };
    let stream = match prototype {
        Some(prototype) => new_object(agent, STREAM, prototype, state)?,
        None => new_branded(agent, STREAM, state)?,
    };
    super::rooted(agent, stream, |agent| {
        let start = Algorithm::Native {
            run: start_algorithm,
            data: start_promise,
        };
        let writable = writable::create_writable(
            agent,
            start,
            Algorithm::Native {
                run: sink_write,
                data: stream,
            },
            Algorithm::Native {
                run: sink_close,
                data: stream,
            },
            Algorithm::Native {
                run: sink_abort,
                data: stream,
            },
            writable_mark,
            writable_size,
        )?;
        stream_of(agent, stream).borrow_mut().writable = writable;
        let readable = readable::create_readable(
            agent,
            start,
            Algorithm::Native {
                run: source_pull,
                data: stream,
            },
            Algorithm::Native {
                run: source_cancel,
                data: stream,
            },
            readable_mark,
            readable_size,
        )?;
        stream_of(agent, stream).borrow_mut().readable = readable;
        set_backpressure(agent, stream, true)?;
        Ok(stream)
    })
}

fn start_algorithm(_: &mut Agent, data: Value, _: &[Value]) -> JsResult<Value> {
    Ok(data)
}

fn set_up_controller(
    agent: &mut Agent,
    stream: Value,
    transform_algorithm: Algorithm,
    flush: Algorithm,
    cancel: Algorithm,
    identity: bool,
) -> JsResult<Value> {
    let controller = new_branded(
        agent,
        CONTROLLER,
        Controller {
            stream,
            finish: Value::UNDEFINED,
            transform: transform_algorithm,
            flush,
            cancel,
            identity,
        },
    )?;
    stream_of(agent, stream).borrow_mut().controller = controller;
    Ok(controller)
}

fn clear_algorithms(agent: &Agent, controller: Value) {
    if let Some(state) = find::<Controller>(agent, controller, CONTROLLER) {
        let mut state = state.borrow_mut();
        state.transform = Algorithm::Noop;
        state.flush = Algorithm::Noop;
        state.cancel = Algorithm::Noop;
        state.identity = false;
    }
}

fn set_backpressure(agent: &mut Agent, stream: Value, backpressure: bool) -> JsResult<()> {
    let state = stream_of(agent, stream);
    let previous = state.borrow().backpressure_change;
    if previous != Value::UNDEFINED {
        resolve(agent, previous, Value::UNDEFINED)?;
    }
    let promise = new_promise(agent)?;
    let mut state = state.borrow_mut();
    state.backpressure_change = promise;
    state.backpressure = Some(backpressure);
    Ok(())
}

fn unblock_write(agent: &mut Agent, stream: Value) -> JsResult<()> {
    if stream_of(agent, stream).borrow().backpressure == Some(true) {
        set_backpressure(agent, stream, false)?;
    }
    Ok(())
}

fn error_writable_and_unblock_write(
    agent: &mut Agent,
    stream: Value,
    error: Value,
) -> JsResult<()> {
    let (controller, writable) = {
        let state = stream_of(agent, stream);
        let state = state.borrow();
        (state.controller, state.writable)
    };
    clear_algorithms(agent, controller);
    let writable_controller = writable::controller_of_stream(agent, writable);
    writable::controller_error_if_needed(agent, writable_controller, error)?;
    unblock_write(agent, stream)
}

fn stream_error(agent: &mut Agent, stream: Value, error: Value) -> JsResult<()> {
    let readable = stream_of(agent, stream).borrow().readable;
    let controller = readable::controller_of(agent, readable);
    readable::controller_error_steps(agent, controller, error)?;
    error_writable_and_unblock_write(agent, stream, error)
}

/// `TransformStreamDefaultControllerEnqueue`.
pub(super) fn controller_enqueue(
    agent: &mut Agent,
    controller: Value,
    chunk: Value,
) -> JsResult<()> {
    let stream = controller_of(agent, controller).borrow().stream;
    let readable = stream_of(agent, stream).borrow().readable;
    let readable_controller = readable::controller_of(agent, readable);
    if !readable::can_close_or_enqueue(agent, readable_controller) {
        return agent.type_error("the readable side cannot be enqueued to");
    }
    match readable::controller_enqueue_steps(agent, readable_controller, chunk) {
        Ok(()) => {}
        Err(Abrupt::Throw(error)) => {
            error_writable_and_unblock_write(agent, stream, error)?;
            let stored = readable::stream_state(agent, readable)
                .map_or(error, |state| state.borrow().stored_error);
            return Err(Abrupt::Throw(stored));
        }
        Err(other) => return Err(other),
    }
    let backpressure = readable::has_backpressure(agent, readable_controller);
    let current = stream_of(agent, stream).borrow().backpressure;
    if Some(backpressure) != current && backpressure {
        set_backpressure(agent, stream, true)?;
    }
    Ok(())
}

fn controller_terminate(agent: &mut Agent, controller: Value) -> JsResult<()> {
    let stream = controller_of(agent, controller).borrow().stream;
    let readable = stream_of(agent, stream).borrow().readable;
    let readable_controller = readable::controller_of(agent, readable);
    readable::controller_close_steps(agent, readable_controller)?;
    let error = type_error_value(agent, "the transform stream was terminated")?;
    error_writable_and_unblock_write(agent, stream, error)
}

fn perform_transform(agent: &mut Agent, controller: Value, chunk: Value) -> JsResult<Value> {
    let (stream, algorithm, identity) = {
        let state = controller_of(agent, controller);
        let state = state.borrow();
        (state.stream, state.transform, state.identity)
    };
    let promise = if identity {
        match controller_enqueue(agent, controller, chunk) {
            Ok(()) => resolved(agent, Value::UNDEFINED)?,
            Err(Abrupt::Throw(error)) => rejected(agent, error)?,
            Err(other) => return Err(other),
        }
    } else {
        Value::object(algorithm.call(agent, &[chunk, controller])?)
    };
    transform(agent, promise, None, Some(transform_failed), &[stream])
}

fn transform_failed(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let stream = agent.host_capture(0);
    let reason = arg(args, 0);
    stream_error(agent, stream, reason)?;
    Err(Abrupt::Throw(reason))
}

fn sink_write(agent: &mut Agent, stream: Value, args: &[Value]) -> JsResult<Value> {
    let chunk = arg(args, 0);
    let (controller, backpressure, change) = {
        let state = stream_of(agent, stream);
        let state = state.borrow();
        (
            state.controller,
            state.backpressure,
            state.backpressure_change,
        )
    };
    if backpressure == Some(true) {
        return transform(
            agent,
            change,
            Some(write_after_backpressure),
            None,
            &[stream, chunk],
        );
    }
    perform_transform(agent, controller, chunk)
}

fn write_after_backpressure(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let stream = agent.host_capture(0);
    let chunk = agent.host_capture(1);
    let (writable, controller) = {
        let state = stream_of(agent, stream);
        let state = state.borrow();
        (state.writable, state.controller)
    };
    if let Some(state) = writable::stream_state(agent, writable) {
        let state = state.borrow();
        if state.state == WritableState::Erroring {
            return Err(Abrupt::Throw(state.stored_error));
        }
    }
    perform_transform(agent, controller, chunk)
}

fn sink_abort(agent: &mut Agent, stream: Value, args: &[Value]) -> JsResult<Value> {
    let reason = arg(args, 0);
    let (controller, readable) = {
        let state = stream_of(agent, stream);
        let state = state.borrow();
        (state.controller, state.readable)
    };
    let existing = controller_of(agent, controller).borrow().finish;
    if existing != Value::UNDEFINED {
        return Ok(existing);
    }
    let finish = new_promise(agent)?;
    let cancel = {
        let state = controller_of(agent, controller);
        let mut state = state.borrow_mut();
        state.finish = finish;
        state.cancel
    };
    let promise = cancel.call(agent, &[reason])?;
    clear_algorithms(agent, controller);
    upon(
        agent,
        Value::object(promise),
        Some(abort_fulfilled),
        Some(abort_rejected),
        &[readable, finish, reason],
    )?;
    Ok(finish)
}

fn abort_fulfilled(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let readable = agent.host_capture(0);
    let finish = agent.host_capture(1);
    let reason = agent.host_capture(2);
    let (errored, stored) = readable_status(agent, readable);
    if errored {
        reject(agent, finish, stored);
    } else {
        let controller = readable::controller_of(agent, readable);
        readable::controller_error_steps(agent, controller, reason)?;
        resolve(agent, finish, Value::UNDEFINED)?;
    }
    Ok(Value::UNDEFINED)
}

fn abort_rejected(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let readable = agent.host_capture(0);
    let finish = agent.host_capture(1);
    let reason = arg(args, 0);
    let controller = readable::controller_of(agent, readable);
    readable::controller_error_steps(agent, controller, reason)?;
    reject(agent, finish, reason);
    Ok(Value::UNDEFINED)
}

fn readable_status(agent: &Agent, readable: Value) -> (bool, Value) {
    readable::stream_state(agent, readable).map_or((false, Value::UNDEFINED), |state| {
        let state = state.borrow();
        (state.state == ReadableState::Errored, state.stored_error)
    })
}

fn sink_close(agent: &mut Agent, stream: Value, _: &[Value]) -> JsResult<Value> {
    let (controller, readable) = {
        let state = stream_of(agent, stream);
        let state = state.borrow();
        (state.controller, state.readable)
    };
    let existing = controller_of(agent, controller).borrow().finish;
    if existing != Value::UNDEFINED {
        return Ok(existing);
    }
    let finish = new_promise(agent)?;
    let flush = {
        let state = controller_of(agent, controller);
        let mut state = state.borrow_mut();
        state.finish = finish;
        state.flush
    };
    let promise = flush.call(agent, &[controller])?;
    clear_algorithms(agent, controller);
    upon(
        agent,
        Value::object(promise),
        Some(close_fulfilled),
        Some(close_rejected),
        &[readable, finish],
    )?;
    Ok(finish)
}

fn close_fulfilled(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let readable = agent.host_capture(0);
    let finish = agent.host_capture(1);
    let (errored, stored) = readable_status(agent, readable);
    if errored {
        reject(agent, finish, stored);
    } else {
        let controller = readable::controller_of(agent, readable);
        readable::controller_close_steps(agent, controller)?;
        resolve(agent, finish, Value::UNDEFINED)?;
    }
    Ok(Value::UNDEFINED)
}

fn close_rejected(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let readable = agent.host_capture(0);
    let finish = agent.host_capture(1);
    let reason = arg(args, 0);
    let controller = readable::controller_of(agent, readable);
    readable::controller_error_steps(agent, controller, reason)?;
    reject(agent, finish, reason);
    Ok(Value::UNDEFINED)
}

fn source_pull(agent: &mut Agent, stream: Value, _: &[Value]) -> JsResult<Value> {
    set_backpressure(agent, stream, false)?;
    Ok(stream_of(agent, stream).borrow().backpressure_change)
}

fn source_cancel(agent: &mut Agent, stream: Value, args: &[Value]) -> JsResult<Value> {
    let reason = arg(args, 0);
    let (controller, writable) = {
        let state = stream_of(agent, stream);
        let state = state.borrow();
        (state.controller, state.writable)
    };
    let existing = controller_of(agent, controller).borrow().finish;
    if existing != Value::UNDEFINED {
        return Ok(existing);
    }
    let finish = new_promise(agent)?;
    let cancel = {
        let state = controller_of(agent, controller);
        let mut state = state.borrow_mut();
        state.finish = finish;
        state.cancel
    };
    let promise = cancel.call(agent, &[reason])?;
    clear_algorithms(agent, controller);
    upon(
        agent,
        Value::object(promise),
        Some(cancel_fulfilled),
        Some(cancel_rejected),
        &[stream, writable, finish, reason],
    )?;
    Ok(finish)
}

fn cancel_fulfilled(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let stream = agent.host_capture(0);
    let writable = agent.host_capture(1);
    let finish = agent.host_capture(2);
    let reason = agent.host_capture(3);
    let (errored, stored) =
        writable::stream_state(agent, writable).map_or((false, Value::UNDEFINED), |state| {
            let state = state.borrow();
            (state.state == WritableState::Errored, state.stored_error)
        });
    if errored {
        reject(agent, finish, stored);
    } else {
        let controller = writable::controller_of_stream(agent, writable);
        writable::controller_error_if_needed(agent, controller, reason)?;
        unblock_write(agent, stream)?;
        resolve(agent, finish, Value::UNDEFINED)?;
    }
    Ok(Value::UNDEFINED)
}

fn cancel_rejected(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let stream = agent.host_capture(0);
    let writable = agent.host_capture(1);
    let finish = agent.host_capture(2);
    let reason = arg(args, 0);
    let controller = writable::controller_of_stream(agent, writable);
    writable::controller_error_if_needed(agent, controller, reason)?;
    unblock_write(agent, stream)?;
    reject(agent, finish, reason);
    Ok(Value::UNDEFINED)
}

// ---- interface ------------------------------------------------------------------------

/// Whether `value` is a `TransformStream`.
pub(super) fn is_transform_stream(agent: &Agent, value: Value) -> bool {
    find::<Stream>(agent, value, STREAM).is_some()
}

/// The `[readable, writable]` sides of a transform stream.
pub(super) fn sides(agent: &Agent, stream: Value) -> [Value; 2] {
    let state = stream_of(agent, stream);
    let state = state.borrow();
    [state.readable, state.writable]
}

/// Create a `TransformStream` wrapping already-created `readable` and
/// `writable` sides (Streams §8.3 transfer-receiving steps).
pub(super) fn create_from_sides(
    agent: &mut Agent,
    readable: Value,
    writable: Value,
) -> JsResult<Value> {
    new_branded(
        agent,
        STREAM,
        Stream {
            readable,
            writable,
            backpressure: None,
            backpressure_change: Value::UNDEFINED,
            controller: Value::UNDEFINED,
        },
    )
}

fn readable_getter(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    Ok(this::<Stream>(agent, receiver, STREAM)?.borrow().readable)
}

fn writable_getter(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    Ok(this::<Stream>(agent, receiver, STREAM)?.borrow().writable)
}

fn desired_size(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let state = this::<Controller>(agent, receiver, CONTROLLER)?;
    let stream = state.borrow().stream;
    let readable = stream_of(agent, stream).borrow().readable;
    let controller = readable::controller_of(agent, readable);
    Ok(readable::desired_size(agent, controller).map_or(Value::NULL, Value::number))
}

fn enqueue_method(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    this::<Controller>(agent, receiver, CONTROLLER)?;
    controller_enqueue(agent, receiver, arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

fn error_method(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let state = this::<Controller>(agent, receiver, CONTROLLER)?;
    let stream = state.borrow().stream;
    stream_error(agent, stream, arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

fn terminate_method(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    this::<Controller>(agent, receiver, CONTROLLER)?;
    controller_terminate(agent, receiver)?;
    Ok(Value::UNDEFINED)
}
