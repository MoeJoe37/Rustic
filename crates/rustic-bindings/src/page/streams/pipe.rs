//! Piping (Streams §4.9.1 `ReadableStreamPipeTo`) and `pipeThrough`.
//!
//! The pipe reads with a default reader and writes with a default writer,
//! waiting for the writer's `ready` promise before each read, so the
//! destination's backpressure bounds the chunks in flight. Shutdown
//! follows the standard's order: finish pending writes when the
//! destination is still writable, run the action, release both locks,
//! then settle the returned promise.

use rustic_js::runtime::{Abrupt, Agent, JsResult, Value};

use super::readable::{self, Request, State as ReadableState, Steps};
use super::writable::{self, State as WritableState};
use super::{
    Trace, arg, find, member, new_object, new_promise, reject, rejected, resolve, resolved,
    transform, type_error_value, upon,
};
use crate::page::abort;

const PIPE: &str = "ReadableStream pipe state";

#[derive(Clone, Copy, Debug)]
enum Action {
    AbortDestination(Value),
    CancelSource(Value),
    CloseDestination,
    /// The signal fired: abort and/or cancel as the options allow.
    Signal(Value),
}

struct Pipe {
    source: Value,
    destination: Value,
    reader: Value,
    writer: Value,
    prevent_abort: bool,
    prevent_cancel: bool,
    prevent_close: bool,
    signal: Value,
    algorithm: Option<u32>,
    shutting_down: bool,
    current_write: Value,
    promise: Value,
    pending_action: Option<Action>,
    original_error: Option<Value>,
}

impl Trace for Pipe {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        for value in [
            self.source,
            self.destination,
            self.reader,
            self.writer,
            self.signal,
            self.current_write,
            self.promise,
        ] {
            visit(value);
        }
        if let Some(
            Action::AbortDestination(value) | Action::CancelSource(value) | Action::Signal(value),
        ) = self.pending_action
        {
            visit(value);
        }
        if let Some(error) = self.original_error {
            visit(error);
        }
    }
}

type Shared<T> = std::rc::Rc<std::cell::RefCell<T>>;

fn pipe_state(agent: &Agent, pipe: Value) -> Shared<Pipe> {
    find(agent, pipe, PIPE).expect("pipe state")
}

struct Options {
    prevent_abort: bool,
    prevent_cancel: bool,
    prevent_close: bool,
    signal: Value,
}

fn convert_options(agent: &mut Agent, options: Value) -> JsResult<Options> {
    let options = super::dictionary(agent, options, "the pipe options")?;
    let prevent_abort = member(agent, options, "preventAbort")?;
    let prevent_abort = agent.to_boolean(prevent_abort);
    let prevent_cancel = member(agent, options, "preventCancel")?;
    let prevent_cancel = agent.to_boolean(prevent_cancel);
    let prevent_close = member(agent, options, "preventClose")?;
    let prevent_close = agent.to_boolean(prevent_close);
    let signal = member(agent, options, "signal")?;
    if signal != Value::UNDEFINED && !abort::is_signal(agent, signal) {
        return agent.type_error("signal must be an AbortSignal");
    }
    Ok(Options {
        prevent_abort,
        prevent_cancel,
        prevent_close,
        signal,
    })
}

pub(super) fn pipe_to(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let rejected_type_error = |agent: &mut Agent, message: &str| {
        let error = type_error_value(agent, message)?;
        rejected(agent, error)
    };
    if readable::stream_state(agent, receiver).is_none() {
        return rejected_type_error(agent, "expected a ReadableStream");
    }
    let destination = arg(args, 0);
    if writable::stream_state(agent, destination).is_none() {
        return rejected_type_error(agent, "the destination must be a WritableStream");
    }
    let options = match convert_options(agent, arg(args, 1)) {
        Ok(options) => options,
        Err(Abrupt::Throw(error)) => return rejected(agent, error),
        Err(other) => return Err(other),
    };
    if readable::is_locked(agent, receiver) {
        return rejected_type_error(agent, "the source stream is locked");
    }
    if writable::is_locked(agent, destination) {
        return rejected_type_error(agent, "the destination stream is locked");
    }
    start(agent, receiver, destination, options)
}

pub(super) fn pipe_through(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    if readable::stream_state(agent, receiver).is_none() {
        return agent.type_error("expected a ReadableStream");
    }
    let pair = arg(args, 0);
    if pair.as_object().is_none() {
        return agent.type_error("pipeThrough expects a readable/writable pair");
    }
    let readable_side = member(agent, pair, "readable")?;
    if readable::stream_state(agent, readable_side).is_none() {
        return agent.type_error("the pair's readable must be a ReadableStream");
    }
    let writable_side = member(agent, pair, "writable")?;
    if writable::stream_state(agent, writable_side).is_none() {
        return agent.type_error("the pair's writable must be a WritableStream");
    }
    let options = convert_options(agent, arg(args, 1))?;
    if readable::is_locked(agent, receiver) {
        return agent.type_error("the source stream is locked");
    }
    if writable::is_locked(agent, writable_side) {
        return agent.type_error("the destination stream is locked");
    }
    let promise = start(agent, receiver, writable_side, options)?;
    super::mark_handled(agent, promise);
    Ok(readable_side)
}

fn start(
    agent: &mut Agent,
    source: Value,
    destination: Value,
    options: Options,
) -> JsResult<Value> {
    let reader = readable::acquire_default_reader(agent, source)?;
    let writer = writable::acquire_writer(agent, destination)?;
    if let Some(state) = readable::stream_state(agent, source) {
        state.borrow_mut().disturbed = true;
    }
    let current_write = resolved(agent, Value::UNDEFINED)?;
    let promise = new_promise(agent)?;
    let pipe = new_object(
        agent,
        PIPE,
        agent.intrinsics.object_prototype,
        Pipe {
            source,
            destination,
            reader,
            writer,
            prevent_abort: options.prevent_abort,
            prevent_cancel: options.prevent_cancel,
            prevent_close: options.prevent_close,
            signal: options.signal,
            algorithm: None,
            shutting_down: false,
            current_write,
            promise,
            pending_action: None,
            original_error: None,
        },
    )?;
    super::rooted(agent, pipe, |agent| {
        if options.signal != Value::UNDEFINED {
            if abort::status(agent, options.signal).is_some_and(|(aborted, _)| aborted) {
                signal_aborted(agent, pipe, &[])?;
                return Ok(promise);
            }
            let id = abort::add_algorithm(
                agent,
                options.signal,
                abort::Algorithm {
                    run: signal_aborted,
                    data: pipe,
                },
            )?;
            pipe_state(agent, pipe).borrow_mut().algorithm = Some(id);
        }
        // Errors and closure on either side.
        let source_state = readable::stream_state(agent, source).expect("source");
        let (source_status, source_error) = {
            let state = source_state.borrow();
            (state.state, state.stored_error)
        };
        let reader_closed =
            readable::reader_state(agent, reader).map_or(Value::UNDEFINED, |r| r.borrow().closed);
        if source_status == ReadableState::Errored {
            source_errored_steps(agent, pipe, source_error)?;
        } else {
            upon(agent, reader_closed, None, Some(source_errored), &[pipe])?;
        }
        let destination_state = writable::stream_state(agent, destination).expect("destination");
        let (destination_status, destination_error) = {
            let state = destination_state.borrow();
            (state.state, state.stored_error)
        };
        let writer_closed =
            writable::writer_state(agent, writer).map_or(Value::UNDEFINED, |w| w.borrow().closed);
        if destination_status == WritableState::Errored {
            destination_errored_steps(agent, pipe, destination_error)?;
        } else {
            upon(
                agent,
                writer_closed,
                None,
                Some(destination_errored),
                &[pipe],
            )?;
        }
        let source_status = source_state.borrow().state;
        if source_status == ReadableState::Closed {
            source_closed_steps(agent, pipe)?;
        } else {
            upon(agent, reader_closed, Some(source_closed), None, &[pipe])?;
        }
        let destination_status = destination_state.borrow().state;
        if writable::close_queued_or_in_flight(agent, destination)
            || destination_status == WritableState::Closed
        {
            let error = type_error_value(agent, "the destination stream closed")?;
            let prevent_cancel = pipe_state(agent, pipe).borrow().prevent_cancel;
            if prevent_cancel {
                shutdown(agent, pipe, Some(error))?;
            } else {
                shutdown_with_action(agent, pipe, Action::CancelSource(error), Some(error))?;
            }
        }
        pipe_step(agent, pipe)?;
        Ok(promise)
    })
}

fn pipe_step(agent: &mut Agent, pipe: Value) -> JsResult<()> {
    let (shutting_down, writer) = {
        let state = pipe_state(agent, pipe);
        let state = state.borrow();
        (state.shutting_down, state.writer)
    };
    if shutting_down {
        return Ok(());
    }
    let ready =
        writable::writer_state(agent, writer).map_or(Value::UNDEFINED, |w| w.borrow().ready);
    let step = transform(agent, ready, Some(read_next), None, &[pipe])?;
    upon(agent, step, Some(step_done), Some(step_failed), &[pipe])
}

fn read_next(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let pipe = agent.host_capture(0);
    let (reader, shutting_down) = {
        let state = pipe_state(agent, pipe);
        let state = state.borrow();
        (state.reader, state.shutting_down)
    };
    if shutting_down {
        return Ok(Value::TRUE);
    }
    let promise = new_promise(agent)?;
    let request = agent.create_array_from_list(&[pipe, promise])?;
    readable::default_reader_read(
        agent,
        reader,
        Request::Steps(Steps {
            chunk: read_chunk,
            close: read_close,
            error: read_error,
            data: Value::object(request),
        }),
    )?;
    Ok(promise)
}

fn request_parts(agent: &mut Agent, request: Value) -> JsResult<(Value, Value)> {
    let object = request.as_object().expect("pipe request");
    let pipe = agent.get(object, rustic_js::runtime::PropertyKey::Index(0))?;
    let promise = agent.get(object, rustic_js::runtime::PropertyKey::Index(1))?;
    Ok((pipe, promise))
}

fn read_chunk(agent: &mut Agent, request: Value, args: &[Value]) -> JsResult<Value> {
    let (pipe, promise) = request_parts(agent, request)?;
    let writer = pipe_state(agent, pipe).borrow().writer;
    let write = writable::writer_write_steps(agent, writer, arg(args, 0))?;
    let current = transform(agent, write, None, Some(ignore), &[])?;
    pipe_state(agent, pipe).borrow_mut().current_write = current;
    resolve(agent, promise, Value::FALSE)?;
    Ok(Value::UNDEFINED)
}

fn ignore(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::UNDEFINED)
}

fn read_close(agent: &mut Agent, request: Value, _: &[Value]) -> JsResult<Value> {
    let (_, promise) = request_parts(agent, request)?;
    resolve(agent, promise, Value::TRUE)?;
    Ok(Value::UNDEFINED)
}

fn read_error(agent: &mut Agent, request: Value, args: &[Value]) -> JsResult<Value> {
    let (_, promise) = request_parts(agent, request)?;
    reject(agent, promise, arg(args, 0));
    Ok(Value::UNDEFINED)
}

fn step_done(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let pipe = agent.host_capture(0);
    if !agent.to_boolean(arg(args, 0)) {
        pipe_step(agent, pipe)?;
    }
    Ok(Value::UNDEFINED)
}

fn step_failed(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::UNDEFINED)
}

fn source_errored(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let pipe = agent.host_capture(0);
    source_errored_steps(agent, pipe, arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

fn source_errored_steps(agent: &mut Agent, pipe: Value, error: Value) -> JsResult<()> {
    if pipe_state(agent, pipe).borrow().prevent_abort {
        shutdown(agent, pipe, Some(error))
    } else {
        shutdown_with_action(agent, pipe, Action::AbortDestination(error), Some(error))
    }
}

fn destination_errored(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let pipe = agent.host_capture(0);
    destination_errored_steps(agent, pipe, arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

fn destination_errored_steps(agent: &mut Agent, pipe: Value, error: Value) -> JsResult<()> {
    if pipe_state(agent, pipe).borrow().prevent_cancel {
        shutdown(agent, pipe, Some(error))
    } else {
        shutdown_with_action(agent, pipe, Action::CancelSource(error), Some(error))
    }
}

fn source_closed(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let pipe = agent.host_capture(0);
    source_closed_steps(agent, pipe)?;
    Ok(Value::UNDEFINED)
}

fn source_closed_steps(agent: &mut Agent, pipe: Value) -> JsResult<()> {
    if pipe_state(agent, pipe).borrow().prevent_close {
        shutdown(agent, pipe, None)
    } else {
        shutdown_with_action(agent, pipe, Action::CloseDestination, None)
    }
}

fn signal_aborted(agent: &mut Agent, pipe: Value, _: &[Value]) -> JsResult<Value> {
    let signal = pipe_state(agent, pipe).borrow().signal;
    let reason = abort::status(agent, signal).map_or(Value::UNDEFINED, |(_, reason)| reason);
    shutdown_with_action(agent, pipe, Action::Signal(reason), Some(reason))?;
    Ok(Value::UNDEFINED)
}

/// Whether pending writes must finish before shutting down.
fn destination_writable(agent: &Agent, pipe: Value) -> bool {
    let destination = pipe_state(agent, pipe).borrow().destination;
    writable::stream_state(agent, destination)
        .is_some_and(|state| state.borrow().state == WritableState::Writable)
        && !writable::close_queued_or_in_flight(agent, destination)
}

fn shutdown_with_action(
    agent: &mut Agent,
    pipe: Value,
    action: Action,
    error: Option<Value>,
) -> JsResult<()> {
    let state = pipe_state(agent, pipe);
    {
        let mut state = state.borrow_mut();
        if state.shutting_down {
            return Ok(());
        }
        state.shutting_down = true;
        state.pending_action = Some(action);
        state.original_error = error;
    }
    if destination_writable(agent, pipe) {
        let wait = wait_for_writes(agent, pipe)?;
        upon(agent, wait, Some(run_action), None, &[pipe])
    } else {
        run_action(agent, Value::UNDEFINED, &[pipe]).map(drop)
    }
}

fn run_action(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let pipe = if args.len() == 1 && find::<Pipe>(agent, args[0], PIPE).is_some() {
        args[0]
    } else {
        agent.host_capture(0)
    };
    let (action, source, destination, writer, prevent_abort, prevent_cancel) = {
        let state = pipe_state(agent, pipe);
        let state = state.borrow();
        (
            state.pending_action.expect("a shutdown action"),
            state.source,
            state.destination,
            state.writer,
            state.prevent_abort,
            state.prevent_cancel,
        )
    };
    let promise = match action {
        Action::AbortDestination(error) => writable::abort_stream(agent, destination, error)?,
        Action::CancelSource(error) => readable::cancel_stream(agent, source, error)?,
        Action::CloseDestination => writable::writer_close_with_error_propagation(agent, writer)?,
        Action::Signal(reason) => {
            let mut promises = Vec::new();
            if !prevent_abort {
                let writable_now = writable::stream_state(agent, destination)
                    .is_some_and(|state| state.borrow().state == WritableState::Writable);
                promises.push(if writable_now {
                    writable::abort_stream(agent, destination, reason)?
                } else {
                    resolved(agent, Value::UNDEFINED)?
                });
            }
            if !prevent_cancel {
                let readable_now = readable::readable_is_readable(agent, source);
                promises.push(if readable_now {
                    readable::cancel_stream(agent, source, reason)?
                } else {
                    resolved(agent, Value::UNDEFINED)?
                });
            }
            all(agent, &promises)?
        }
    };
    upon(
        agent,
        promise,
        Some(action_fulfilled),
        Some(action_rejected),
        &[pipe],
    )?;
    Ok(Value::UNDEFINED)
}

/// `Promise.all` over intrinsic promises without observable lookups.
fn all(agent: &mut Agent, promises: &[Value]) -> JsResult<Value> {
    let result = new_promise(agent)?;
    if promises.is_empty() {
        resolve(agent, result, Value::UNDEFINED)?;
        return Ok(result);
    }
    let counter = agent.create_array_from_list(&[Value::number(promises.len() as f64), result])?;
    for &promise in promises {
        upon(
            agent,
            promise,
            Some(all_fulfilled),
            Some(all_rejected),
            &[Value::object(counter)],
        )?;
    }
    Ok(result)
}

fn all_fulfilled(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let counter = agent.host_capture(0).as_object().expect("counter");
    let key = rustic_js::runtime::PropertyKey::Index(0);
    let left = agent.get(counter, key)?.as_number().unwrap_or(0.0) - 1.0;
    agent.set(counter, key, Value::number(left), true)?;
    if left == 0.0 {
        let result = agent.get(counter, rustic_js::runtime::PropertyKey::Index(1))?;
        resolve(agent, result, Value::UNDEFINED)?;
    }
    Ok(Value::UNDEFINED)
}

fn all_rejected(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let counter = agent.host_capture(0).as_object().expect("counter");
    let result = agent.get(counter, rustic_js::runtime::PropertyKey::Index(1))?;
    reject(agent, result, arg(args, 0));
    Ok(Value::UNDEFINED)
}

fn action_fulfilled(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let pipe = agent.host_capture(0);
    let error = pipe_state(agent, pipe).borrow().original_error;
    finalize(agent, pipe, error)?;
    Ok(Value::UNDEFINED)
}

fn action_rejected(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let pipe = agent.host_capture(0);
    finalize(agent, pipe, Some(arg(args, 0)))?;
    Ok(Value::UNDEFINED)
}

fn shutdown(agent: &mut Agent, pipe: Value, error: Option<Value>) -> JsResult<()> {
    let state = pipe_state(agent, pipe);
    {
        let mut state = state.borrow_mut();
        if state.shutting_down {
            return Ok(());
        }
        state.shutting_down = true;
        state.original_error = error;
    }
    if destination_writable(agent, pipe) {
        let wait = wait_for_writes(agent, pipe)?;
        upon(agent, wait, Some(finalize_after_wait), None, &[pipe])
    } else {
        finalize(agent, pipe, error)
    }
}

fn finalize_after_wait(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let pipe = agent.host_capture(0);
    let error = pipe_state(agent, pipe).borrow().original_error;
    finalize(agent, pipe, error)?;
    Ok(Value::UNDEFINED)
}

fn wait_for_writes(agent: &mut Agent, pipe: Value) -> JsResult<Value> {
    let current = pipe_state(agent, pipe).borrow().current_write;
    transform(agent, current, Some(writes_settled), None, &[pipe, current])
}

fn writes_settled(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let pipe = agent.host_capture(0);
    let old = agent.host_capture(1);
    let current = pipe_state(agent, pipe).borrow().current_write;
    if current != old {
        return wait_for_writes(agent, pipe);
    }
    Ok(Value::UNDEFINED)
}

fn finalize(agent: &mut Agent, pipe: Value, error: Option<Value>) -> JsResult<()> {
    let (reader, writer, signal, algorithm, promise) = {
        let state = pipe_state(agent, pipe);
        let state = state.borrow();
        (
            state.reader,
            state.writer,
            state.signal,
            state.algorithm,
            state.promise,
        )
    };
    writable::writer_release(agent, writer)?;
    readable::default_reader_release(agent, reader)?;
    if let Some(id) = algorithm {
        abort::remove_algorithm(agent, signal, id);
    }
    match error {
        Some(error) => reject(agent, promise, error),
        None => resolve(agent, promise, Value::UNDEFINED)?,
    }
    Ok(())
}
