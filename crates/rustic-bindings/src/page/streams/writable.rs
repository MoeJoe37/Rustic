//! Writable streams (Streams §5): `WritableStream`, its default writer and
//! controller.

use std::collections::VecDeque;

use rustic_js::runtime::{Abrupt, Agent, JsResult, Value};

use super::strategy;
use super::{
    arg, callback_member, find, mark_handled, member, method_algorithm, new_branded, new_object,
    new_promise, reject, rejected, resolve, resolved, this, type_error_value, upon, Algorithm,
    Trace,
};

pub(super) const STREAM: &str = "WritableStream";
pub(super) const WRITER: &str = "WritableStreamDefaultWriter";
pub(super) const CONTROLLER: &str = "WritableStreamDefaultController";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    Writable,
    Closed,
    Erroring,
    Errored,
}

#[derive(Clone, Copy, Debug)]
struct AbortRequest {
    promise: Value,
    reason: Value,
    was_already_erroring: bool,
}

pub(super) struct Stream {
    pub(super) state: State,
    pub(super) stored_error: Value,
    pub(super) writer: Value,
    pub(super) controller: Value,
    in_flight_write: Value,
    close_request: Value,
    in_flight_close: Value,
    pending_abort: Option<AbortRequest>,
    write_requests: VecDeque<Value>,
    pub(super) backpressure: bool,
}

impl Trace for Stream {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        for value in [
            self.stored_error,
            self.writer,
            self.controller,
            self.in_flight_write,
            self.close_request,
            self.in_flight_close,
        ] {
            visit(value);
        }
        if let Some(request) = &self.pending_abort {
            visit(request.promise);
            visit(request.reason);
        }
        for &request in &self.write_requests {
            visit(request);
        }
    }
}

pub(super) struct Writer {
    pub(super) stream: Value,
    pub(super) ready: Value,
    pub(super) closed: Value,
}

impl Trace for Writer {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.stream);
        visit(self.ready);
        visit(self.closed);
    }
}

#[derive(Clone, Copy, Debug)]
enum Entry {
    Chunk(Value, f64),
    Close,
}

pub(super) struct Controller {
    stream: Value,
    queue: VecDeque<Entry>,
    queue_total: f64,
    signal: Value,
    started: bool,
    high_water_mark: f64,
    /// `None` once the algorithms are cleared.
    size: Option<Value>,
    write: Algorithm,
    close: Algorithm,
    abort: Algorithm,
}

impl Trace for Controller {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.stream);
        visit(self.signal);
        if let Some(size) = self.size {
            visit(size);
        }
        for entry in &self.queue {
            if let Entry::Chunk(value, _) = entry {
                visit(*value);
            }
        }
        self.write.trace(visit);
        self.close.trace(visit);
        self.abort.trace(visit);
    }
}

type Shared<T> = std::rc::Rc<std::cell::RefCell<T>>;

pub(super) fn stream_state(agent: &Agent, stream: Value) -> Option<Shared<Stream>> {
    find(agent, stream, STREAM)
}

fn stream_of(agent: &Agent, stream: Value) -> Shared<Stream> {
    stream_state(agent, stream).expect("a WritableStream")
}

pub(super) fn writer_state(agent: &Agent, writer: Value) -> Option<Shared<Writer>> {
    find(agent, writer, WRITER)
}

fn controller_state(agent: &Agent, controller: Value) -> Option<Shared<Controller>> {
    find(agent, controller, CONTROLLER)
}

fn controller_of(agent: &Agent, controller: Value) -> Shared<Controller> {
    controller_state(agent, controller).expect("a WritableStreamDefaultController")
}

fn is_pending(agent: &Agent, promise: Value) -> bool {
    promise
        .as_object()
        .is_some_and(|promise| agent.promise_rejected(promise).is_none())
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    super::install_plain(
        agent,
        STREAM,
        construct,
        0,
        &[("locked", "get locked", locked)],
        &[
            ("abort", abort_method, 0),
            ("close", close_method, 0),
            ("getWriter", get_writer, 0),
        ],
    )?;
    super::install_plain(
        agent,
        WRITER,
        construct_writer,
        1,
        &[
            ("closed", "get closed", writer_closed),
            ("desiredSize", "get desiredSize", writer_desired_size),
            ("ready", "get ready", writer_ready),
        ],
        &[
            ("abort", writer_abort, 0),
            ("close", writer_close, 0),
            ("releaseLock", writer_release_lock, 0),
            ("write", writer_write, 0),
        ],
    )?;
    super::install_plain(
        agent,
        CONTROLLER,
        super::super::illegal_constructor,
        0,
        &[("signal", "get signal", controller_signal)],
        &[("error", controller_error_method, 0)],
    )
}

// ---- construction -------------------------------------------------------------

fn new_stream_state() -> Stream {
    Stream {
        state: State::Writable,
        stored_error: Value::UNDEFINED,
        writer: Value::UNDEFINED,
        controller: Value::UNDEFINED,
        in_flight_write: Value::UNDEFINED,
        close_request: Value::UNDEFINED,
        in_flight_close: Value::UNDEFINED,
        pending_abort: None,
        write_requests: VecDeque::new(),
        backpressure: false,
    }
}

fn construct(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(target) = agent.new_target() else {
        return agent.type_error("WritableStream requires construction");
    };
    let sink = arg(args, 0);
    if !sink.is_nullish() && sink.as_object().is_none() {
        return agent.type_error("the underlying sink must be an object");
    }
    let strategy = strategy::convert(agent, arg(args, 1))?;
    let sink = if sink == Value::UNDEFINED {
        Value::NULL
    } else {
        sink
    };
    let abort = callback_member(agent, sink, "abort")?;
    let close = callback_member(agent, sink, "close")?;
    let start = callback_member(agent, sink, "start")?;
    let kind = member(agent, sink, "type")?;
    let write = callback_member(agent, sink, "write")?;
    if kind != Value::UNDEFINED {
        return super::range_error(agent, "the underlying sink type must be undefined");
    }
    let prototype = agent.host_prototype_from_new_target(STREAM, target)?;
    let stream = new_object(agent, STREAM, prototype, new_stream_state())?;
    super::rooted(agent, stream, |agent| {
        let high_water_mark = strategy::high_water_mark(agent, &strategy, 1.0)?;
        let controller = new_controller(agent, stream)?;
        set_up_controller(
            agent,
            stream,
            controller,
            method_algorithm(sink, start),
            method_algorithm(sink, write),
            method_algorithm(sink, close),
            method_algorithm(sink, abort),
            high_water_mark,
            strategy.size,
        )?;
        Ok(stream)
    })
}

fn new_controller(agent: &mut Agent, stream: Value) -> JsResult<Value> {
    let signal = super::super::abort::new_signal(agent)?;
    super::rooted(agent, signal, |agent| {
        new_branded(
            agent,
            CONTROLLER,
            Controller {
                stream,
                queue: VecDeque::new(),
                queue_total: 0.0,
                signal,
                started: false,
                high_water_mark: 1.0,
                size: Some(Value::UNDEFINED),
                write: Algorithm::Noop,
                close: Algorithm::Noop,
                abort: Algorithm::Noop,
            },
        )
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "the Streams abstract operation's parameters"
)]
fn set_up_controller(
    agent: &mut Agent,
    stream: Value,
    controller: Value,
    start: Algorithm,
    write: Algorithm,
    close: Algorithm,
    abort: Algorithm,
    high_water_mark: f64,
    size: Value,
) -> JsResult<()> {
    {
        let state = controller_of(agent, controller);
        let mut state = state.borrow_mut();
        state.high_water_mark = high_water_mark;
        state.size = Some(size);
        state.write = write;
        state.close = close;
        state.abort = abort;
    }
    stream_of(agent, stream).borrow_mut().controller = controller;
    let backpressure = get_backpressure(agent, controller);
    update_backpressure(agent, stream, backpressure)?;
    let start_result = super::readable::call_start(agent, start, controller)?;
    let start_promise = resolved(agent, start_result)?;
    upon(
        agent,
        start_promise,
        Some(start_fulfilled),
        Some(start_rejected),
        &[controller],
    )
}

fn start_fulfilled(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let controller = agent.host_capture(0);
    controller_of(agent, controller).borrow_mut().started = true;
    advance_queue_if_needed(agent, controller)?;
    Ok(Value::UNDEFINED)
}

fn start_rejected(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let controller = agent.host_capture(0);
    let stream = {
        let state = controller_of(agent, controller);
        let mut state = state.borrow_mut();
        state.started = true;
        state.stream
    };
    deal_with_rejection(agent, stream, arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

/// `CreateWritableStream` for internal sinks.
#[allow(
    clippy::too_many_arguments,
    reason = "the Streams abstract operation's parameters"
)]
pub(super) fn create_writable(
    agent: &mut Agent,
    start: Algorithm,
    write: Algorithm,
    close: Algorithm,
    abort: Algorithm,
    high_water_mark: f64,
    size: Value,
) -> JsResult<Value> {
    let stream = new_branded(agent, STREAM, new_stream_state())?;
    super::rooted(agent, stream, |agent| {
        let controller = new_controller(agent, stream)?;
        set_up_controller(
            agent,
            stream,
            controller,
            start,
            write,
            close,
            abort,
            high_water_mark,
            size,
        )?;
        Ok(stream)
    })
}

// ---- stream operations -----------------------------------------------------------

pub(super) fn is_locked(agent: &Agent, stream: Value) -> bool {
    stream_state(agent, stream).is_some_and(|state| state.borrow().writer != Value::UNDEFINED)
}

/// `WritableStreamAbort(stream, reason)`.
pub(super) fn abort_stream(agent: &mut Agent, stream: Value, reason: Value) -> JsResult<Value> {
    let state = stream_of(agent, stream);
    let current = state.borrow().state;
    if matches!(current, State::Closed | State::Errored) {
        return resolved(agent, Value::UNDEFINED);
    }
    let controller = state.borrow().controller;
    let signal = controller_of(agent, controller).borrow().signal;
    super::super::abort::signal_abort(agent, signal, reason)?;
    let current = state.borrow().state;
    if matches!(current, State::Closed | State::Errored) {
        return resolved(agent, Value::UNDEFINED);
    }
    if let Some(request) = state.borrow().pending_abort {
        return Ok(request.promise);
    }
    let was_already_erroring = current == State::Erroring;
    let reason = if was_already_erroring {
        Value::UNDEFINED
    } else {
        reason
    };
    let promise = new_promise(agent)?;
    state.borrow_mut().pending_abort = Some(AbortRequest {
        promise,
        reason,
        was_already_erroring,
    });
    if !was_already_erroring {
        start_erroring(agent, stream, reason)?;
    }
    Ok(promise)
}

/// `WritableStreamClose(stream)`.
pub(super) fn close_stream(agent: &mut Agent, stream: Value) -> JsResult<Value> {
    let state = stream_of(agent, stream);
    let current = state.borrow().state;
    if matches!(current, State::Closed | State::Errored) {
        let error = type_error_value(agent, "the stream is closed or errored")?;
        return rejected(agent, error);
    }
    let promise = new_promise(agent)?;
    let (writer, backpressure, controller) = {
        let mut state = state.borrow_mut();
        state.close_request = promise;
        (state.writer, state.backpressure, state.controller)
    };
    if let Some(writer) = writer_state(agent, writer) {
        if backpressure && current == State::Writable {
            let ready = writer.borrow().ready;
            resolve(agent, ready, Value::UNDEFINED)?;
        }
    }
    controller_close(agent, controller)?;
    Ok(promise)
}

pub(super) fn close_queued_or_in_flight(agent: &Agent, stream: Value) -> bool {
    stream_state(agent, stream).is_some_and(|state| {
        let state = state.borrow();
        state.close_request != Value::UNDEFINED || state.in_flight_close != Value::UNDEFINED
    })
}

fn deal_with_rejection(agent: &mut Agent, stream: Value, error: Value) -> JsResult<()> {
    if stream_of(agent, stream).borrow().state == State::Writable {
        return start_erroring(agent, stream, error);
    }
    finish_erroring(agent, stream)
}

fn finish_erroring(agent: &mut Agent, stream: Value) -> JsResult<()> {
    let state = stream_of(agent, stream);
    let (controller, stored_error, requests) = {
        let mut state = state.borrow_mut();
        state.state = State::Errored;
        (
            state.controller,
            state.stored_error,
            std::mem::take(&mut state.write_requests),
        )
    };
    {
        let controller = controller_of(agent, controller);
        let mut controller = controller.borrow_mut();
        controller.queue.clear();
        controller.queue_total = 0.0;
    }
    for request in requests {
        reject(agent, request, stored_error);
    }
    let Some(request) = state.borrow_mut().pending_abort.take() else {
        return reject_close_and_closed_if_needed(agent, stream);
    };
    if request.was_already_erroring {
        reject(agent, request.promise, stored_error);
        return reject_close_and_closed_if_needed(agent, stream);
    }
    let promise = abort_steps(agent, controller, request.reason)?;
    upon(
        agent,
        promise,
        Some(abort_fulfilled),
        Some(abort_rejected),
        &[stream, request.promise],
    )
}

fn abort_fulfilled(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let stream = agent.host_capture(0);
    let promise = agent.host_capture(1);
    resolve(agent, promise, Value::UNDEFINED)?;
    reject_close_and_closed_if_needed(agent, stream)?;
    Ok(Value::UNDEFINED)
}

fn abort_rejected(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let stream = agent.host_capture(0);
    let promise = agent.host_capture(1);
    reject(agent, promise, arg(args, 0));
    reject_close_and_closed_if_needed(agent, stream)?;
    Ok(Value::UNDEFINED)
}

fn finish_in_flight_close(agent: &mut Agent, stream: Value) -> JsResult<()> {
    let state = stream_of(agent, stream);
    let in_flight = std::mem::replace(&mut state.borrow_mut().in_flight_close, Value::UNDEFINED);
    resolve(agent, in_flight, Value::UNDEFINED)?;
    if state.borrow().state == State::Erroring {
        state.borrow_mut().stored_error = Value::UNDEFINED;
        let request = state.borrow_mut().pending_abort.take();
        if let Some(request) = request {
            resolve(agent, request.promise, Value::UNDEFINED)?;
        }
    }
    let writer = {
        let mut state = state.borrow_mut();
        state.state = State::Closed;
        state.writer
    };
    if let Some(writer) = writer_state(agent, writer) {
        let closed = writer.borrow().closed;
        resolve(agent, closed, Value::UNDEFINED)?;
    }
    Ok(())
}

fn finish_in_flight_close_with_error(
    agent: &mut Agent,
    stream: Value,
    error: Value,
) -> JsResult<()> {
    let state = stream_of(agent, stream);
    let in_flight = std::mem::replace(&mut state.borrow_mut().in_flight_close, Value::UNDEFINED);
    reject(agent, in_flight, error);
    let request = state.borrow_mut().pending_abort.take();
    if let Some(request) = request {
        reject(agent, request.promise, error);
    }
    deal_with_rejection(agent, stream, error)
}

fn finish_in_flight_write(agent: &mut Agent, stream: Value) -> JsResult<()> {
    let state = stream_of(agent, stream);
    let in_flight = std::mem::replace(&mut state.borrow_mut().in_flight_write, Value::UNDEFINED);
    resolve(agent, in_flight, Value::UNDEFINED)
}

fn finish_in_flight_write_with_error(
    agent: &mut Agent,
    stream: Value,
    error: Value,
) -> JsResult<()> {
    let state = stream_of(agent, stream);
    let in_flight = std::mem::replace(&mut state.borrow_mut().in_flight_write, Value::UNDEFINED);
    reject(agent, in_flight, error);
    deal_with_rejection(agent, stream, error)
}

fn has_operation_in_flight(state: &Stream) -> bool {
    state.in_flight_write != Value::UNDEFINED || state.in_flight_close != Value::UNDEFINED
}

fn reject_close_and_closed_if_needed(agent: &mut Agent, stream: Value) -> JsResult<()> {
    let state = stream_of(agent, stream);
    let (close_request, stored_error, writer) = {
        let mut state = state.borrow_mut();
        (
            std::mem::replace(&mut state.close_request, Value::UNDEFINED),
            state.stored_error,
            state.writer,
        )
    };
    reject(agent, close_request, stored_error);
    if let Some(writer) = writer_state(agent, writer) {
        let closed = writer.borrow().closed;
        reject(agent, closed, stored_error);
        mark_handled(agent, closed);
    }
    Ok(())
}

fn start_erroring(agent: &mut Agent, stream: Value, reason: Value) -> JsResult<()> {
    let state = stream_of(agent, stream);
    let (controller, writer) = {
        let mut state = state.borrow_mut();
        state.state = State::Erroring;
        state.stored_error = reason;
        (state.controller, state.writer)
    };
    if writer != Value::UNDEFINED {
        ensure_ready_rejected(agent, writer, reason)?;
    }
    let started = controller_of(agent, controller).borrow().started;
    if !has_operation_in_flight(&state.borrow()) && started {
        finish_erroring(agent, stream)?;
    }
    Ok(())
}

fn update_backpressure(agent: &mut Agent, stream: Value, backpressure: bool) -> JsResult<()> {
    let state = stream_of(agent, stream);
    let (writer, current) = {
        let state = state.borrow();
        (state.writer, state.backpressure)
    };
    if let Some(writer) = writer_state(agent, writer) {
        if backpressure != current {
            if backpressure {
                let promise = new_promise(agent)?;
                writer.borrow_mut().ready = promise;
            } else {
                let ready = writer.borrow().ready;
                resolve(agent, ready, Value::UNDEFINED)?;
            }
        }
    }
    state.borrow_mut().backpressure = backpressure;
    Ok(())
}

// ---- writers ------------------------------------------------------------------------

fn new_writer_state() -> Writer {
    Writer {
        stream: Value::UNDEFINED,
        ready: Value::UNDEFINED,
        closed: Value::UNDEFINED,
    }
}

/// `AcquireWritableStreamDefaultWriter(stream)`.
pub(super) fn acquire_writer(agent: &mut Agent, stream: Value) -> JsResult<Value> {
    let writer = new_branded(agent, WRITER, new_writer_state())?;
    set_up_writer(agent, writer, stream)?;
    Ok(writer)
}

fn set_up_writer(agent: &mut Agent, writer: Value, stream: Value) -> JsResult<()> {
    if is_locked(agent, stream) {
        return agent.type_error("the stream is already locked to a writer");
    }
    let state = stream_of(agent, stream);
    let (current, stored_error, backpressure) = {
        let mut state = state.borrow_mut();
        state.writer = writer;
        (state.state, state.stored_error, state.backpressure)
    };
    let (ready, closed) = match current {
        State::Writable => {
            let ready = if !close_queued_or_in_flight(agent, stream) && backpressure {
                new_promise(agent)?
            } else {
                resolved(agent, Value::UNDEFINED)?
            };
            (ready, new_promise(agent)?)
        }
        State::Erroring => {
            let ready = rejected(agent, stored_error)?;
            mark_handled(agent, ready);
            (ready, new_promise(agent)?)
        }
        State::Closed => (
            resolved(agent, Value::UNDEFINED)?,
            resolved(agent, Value::UNDEFINED)?,
        ),
        State::Errored => {
            let ready = rejected(agent, stored_error)?;
            mark_handled(agent, ready);
            let closed = rejected(agent, stored_error)?;
            mark_handled(agent, closed);
            (ready, closed)
        }
    };
    let writer = writer_state(agent, writer).expect("a writer");
    let mut writer = writer.borrow_mut();
    writer.stream = stream;
    writer.ready = ready;
    writer.closed = closed;
    Ok(())
}

fn construct_writer(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(target) = agent.new_target() else {
        return agent.type_error("WritableStreamDefaultWriter requires construction");
    };
    let stream = arg(args, 0);
    if stream_state(agent, stream).is_none() {
        return agent.type_error("expected a WritableStream");
    }
    let prototype = agent.host_prototype_from_new_target(WRITER, target)?;
    let writer = new_object(agent, WRITER, prototype, new_writer_state())?;
    set_up_writer(agent, writer, stream)?;
    Ok(writer)
}

fn ensure_closed_rejected(agent: &mut Agent, writer: Value, error: Value) -> JsResult<()> {
    let state = writer_state(agent, writer).expect("a writer");
    let closed = state.borrow().closed;
    if is_pending(agent, closed) {
        reject(agent, closed, error);
    } else {
        let promise = rejected(agent, error)?;
        state.borrow_mut().closed = promise;
    }
    let closed = state.borrow().closed;
    mark_handled(agent, closed);
    Ok(())
}

fn ensure_ready_rejected(agent: &mut Agent, writer: Value, error: Value) -> JsResult<()> {
    let state = writer_state(agent, writer).expect("a writer");
    let ready = state.borrow().ready;
    if is_pending(agent, ready) {
        reject(agent, ready, error);
    } else {
        let promise = rejected(agent, error)?;
        state.borrow_mut().ready = promise;
    }
    let ready = state.borrow().ready;
    mark_handled(agent, ready);
    Ok(())
}

/// `WritableStreamDefaultWriterGetDesiredSize`.
pub(super) fn writer_get_desired_size(agent: &Agent, writer: Value) -> Option<f64> {
    let stream = writer_state(agent, writer)?.borrow().stream;
    let state = stream_state(agent, stream)?;
    let (current, controller) = {
        let state = state.borrow();
        (state.state, state.controller)
    };
    match current {
        State::Errored | State::Erroring => None,
        State::Closed => Some(0.0),
        State::Writable => Some(controller_desired_size(agent, controller)),
    }
}

/// `WritableStreamDefaultWriterRelease(writer)`.
pub(super) fn writer_release(agent: &mut Agent, writer: Value) -> JsResult<()> {
    let state = writer_state(agent, writer).expect("a writer");
    let stream = state.borrow().stream;
    let error = type_error_value(agent, "the writer's lock was released")?;
    ensure_ready_rejected(agent, writer, error)?;
    ensure_closed_rejected(agent, writer, error)?;
    if let Some(stream) = stream_state(agent, stream) {
        stream.borrow_mut().writer = Value::UNDEFINED;
    }
    state.borrow_mut().stream = Value::UNDEFINED;
    Ok(())
}

/// `WritableStreamDefaultWriterWrite(writer, chunk)`.
pub(super) fn writer_write_steps(
    agent: &mut Agent,
    writer: Value,
    chunk: Value,
) -> JsResult<Value> {
    let stream = writer_state(agent, writer).map_or(Value::UNDEFINED, |w| w.borrow().stream);
    let controller = stream_of(agent, stream).borrow().controller;
    let size = get_chunk_size(agent, controller, chunk)?;
    let current_stream =
        writer_state(agent, writer).map_or(Value::UNDEFINED, |w| w.borrow().stream);
    if current_stream != stream {
        let error = type_error_value(agent, "the writer's lock was released")?;
        return rejected(agent, error);
    }
    let state = stream_of(agent, stream);
    let (current, stored_error) = {
        let state = state.borrow();
        (state.state, state.stored_error)
    };
    if current == State::Errored {
        return rejected(agent, stored_error);
    }
    if close_queued_or_in_flight(agent, stream) || current == State::Closed {
        let error = type_error_value(agent, "the stream is closing or closed")?;
        return rejected(agent, error);
    }
    if current == State::Erroring {
        return rejected(agent, stored_error);
    }
    let promise = new_promise(agent)?;
    {
        let mut state = state.borrow_mut();
        state
            .write_requests
            .try_reserve(1)
            .map_err(|_| Abrupt::OutOfMemory)?;
        state.write_requests.push_back(promise);
    }
    controller_write(agent, controller, chunk, size)?;
    Ok(promise)
}

/// `WritableStreamDefaultWriterCloseWithErrorPropagation(writer)`.
pub(super) fn writer_close_with_error_propagation(
    agent: &mut Agent,
    writer: Value,
) -> JsResult<Value> {
    let stream = writer_state(agent, writer).map_or(Value::UNDEFINED, |w| w.borrow().stream);
    let state = stream_of(agent, stream);
    let (current, stored_error) = {
        let state = state.borrow();
        (state.state, state.stored_error)
    };
    if close_queued_or_in_flight(agent, stream) || current == State::Closed {
        return resolved(agent, Value::UNDEFINED);
    }
    if current == State::Errored {
        return rejected(agent, stored_error);
    }
    close_stream(agent, stream)
}

fn writer_this(agent: &mut Agent, receiver: Value) -> Option<Shared<Writer>> {
    writer_state(agent, receiver)
}

fn rejected_type_error(agent: &mut Agent, message: &str) -> JsResult<Value> {
    let error = type_error_value(agent, message)?;
    rejected(agent, error)
}

fn writer_closed(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    match writer_this(agent, receiver) {
        Some(state) => Ok(state.borrow().closed),
        None => rejected_type_error(agent, "expected a WritableStreamDefaultWriter"),
    }
}

fn writer_ready(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    match writer_this(agent, receiver) {
        Some(state) => Ok(state.borrow().ready),
        None => rejected_type_error(agent, "expected a WritableStreamDefaultWriter"),
    }
}

fn writer_desired_size(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let state = this::<Writer>(agent, receiver, WRITER)?;
    if state.borrow().stream == Value::UNDEFINED {
        return agent.type_error("the writer has no stream");
    }
    Ok(writer_get_desired_size(agent, receiver).map_or(Value::NULL, Value::number))
}

fn writer_abort(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let Some(state) = writer_this(agent, receiver) else {
        return rejected_type_error(agent, "expected a WritableStreamDefaultWriter");
    };
    let stream = state.borrow().stream;
    if stream == Value::UNDEFINED {
        return rejected_type_error(agent, "the writer has no stream");
    }
    abort_stream(agent, stream, arg(args, 0))
}

fn writer_close(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let Some(state) = writer_this(agent, receiver) else {
        return rejected_type_error(agent, "expected a WritableStreamDefaultWriter");
    };
    let stream = state.borrow().stream;
    if stream == Value::UNDEFINED {
        return rejected_type_error(agent, "the writer has no stream");
    }
    if close_queued_or_in_flight(agent, stream) {
        return rejected_type_error(agent, "the stream is already closing");
    }
    close_stream(agent, stream)
}

fn writer_release_lock(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let state = this::<Writer>(agent, receiver, WRITER)?;
    if state.borrow().stream == Value::UNDEFINED {
        return Ok(Value::UNDEFINED);
    }
    writer_release(agent, receiver)?;
    Ok(Value::UNDEFINED)
}

fn writer_write(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let Some(state) = writer_this(agent, receiver) else {
        return rejected_type_error(agent, "expected a WritableStreamDefaultWriter");
    };
    if state.borrow().stream == Value::UNDEFINED {
        return rejected_type_error(agent, "the writer has no stream");
    }
    writer_write_steps(agent, receiver, arg(args, 0))
}

// ---- stream methods ------------------------------------------------------------------

fn locked(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    this::<Stream>(agent, receiver, STREAM)?;
    Ok(Value::boolean(is_locked(agent, receiver)))
}

fn abort_method(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    if stream_state(agent, receiver).is_none() {
        return rejected_type_error(agent, "expected a WritableStream");
    }
    if is_locked(agent, receiver) {
        return rejected_type_error(agent, "cannot abort a locked stream");
    }
    abort_stream(agent, receiver, arg(args, 0))
}

fn close_method(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    if stream_state(agent, receiver).is_none() {
        return rejected_type_error(agent, "expected a WritableStream");
    }
    if is_locked(agent, receiver) {
        return rejected_type_error(agent, "cannot close a locked stream");
    }
    if close_queued_or_in_flight(agent, receiver) {
        return rejected_type_error(agent, "the stream is already closing");
    }
    close_stream(agent, receiver)
}

fn get_writer(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    this::<Stream>(agent, receiver, STREAM)?;
    acquire_writer(agent, receiver)
}

// ---- controller ------------------------------------------------------------------------

fn controller_signal(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    Ok(this::<Controller>(agent, receiver, CONTROLLER)?
        .borrow()
        .signal)
}

fn controller_error_method(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let state = this::<Controller>(agent, receiver, CONTROLLER)?;
    let stream = state.borrow().stream;
    if stream_of(agent, stream).borrow().state != State::Writable {
        return Ok(Value::UNDEFINED);
    }
    controller_error(agent, receiver, arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

fn abort_steps(agent: &mut Agent, controller: Value, reason: Value) -> JsResult<Value> {
    let abort = controller_of(agent, controller).borrow().abort;
    let result = abort.call(agent, &[reason])?;
    clear_algorithms(&mut controller_of(agent, controller).borrow_mut());
    Ok(Value::object(result))
}

fn clear_algorithms(state: &mut Controller) {
    state.write = Algorithm::Noop;
    state.close = Algorithm::Noop;
    state.abort = Algorithm::Noop;
    state.size = None;
}

fn advance_queue_if_needed(agent: &mut Agent, controller: Value) -> JsResult<()> {
    let state = controller_of(agent, controller);
    let (started, stream, front) = {
        let state = state.borrow();
        (state.started, state.stream, state.queue.front().copied())
    };
    if !started {
        return Ok(());
    }
    let stream_state = stream_of(agent, stream);
    let (in_flight, current) = {
        let state = stream_state.borrow();
        (state.in_flight_write, state.state)
    };
    if in_flight != Value::UNDEFINED {
        return Ok(());
    }
    match current {
        State::Closed | State::Errored => return Ok(()),
        State::Erroring => return finish_erroring(agent, stream),
        State::Writable => {}
    }
    match front {
        None => Ok(()),
        Some(Entry::Close) => process_close(agent, controller),
        Some(Entry::Chunk(chunk, _)) => process_write(agent, controller, chunk),
    }
}

fn controller_close(agent: &mut Agent, controller: Value) -> JsResult<()> {
    {
        let state = controller_of(agent, controller);
        let mut state = state.borrow_mut();
        state
            .queue
            .try_reserve(1)
            .map_err(|_| Abrupt::OutOfMemory)?;
        state.queue.push_back(Entry::Close);
    }
    advance_queue_if_needed(agent, controller)
}

/// `WritableStreamDefaultControllerError`.
pub(super) fn controller_error(agent: &mut Agent, controller: Value, error: Value) -> JsResult<()> {
    let stream = {
        let state = controller_of(agent, controller);
        let mut state = state.borrow_mut();
        clear_algorithms(&mut state);
        state.stream
    };
    start_erroring(agent, stream, error)
}

/// `WritableStreamDefaultControllerErrorIfNeeded`.
pub(super) fn controller_error_if_needed(
    agent: &mut Agent,
    controller: Value,
    error: Value,
) -> JsResult<()> {
    let stream = controller_of(agent, controller).borrow().stream;
    if stream_of(agent, stream).borrow().state == State::Writable {
        controller_error(agent, controller, error)?;
    }
    Ok(())
}

fn get_backpressure(agent: &Agent, controller: Value) -> bool {
    controller_desired_size(agent, controller) <= 0.0
}

fn get_chunk_size(agent: &mut Agent, controller: Value, chunk: Value) -> JsResult<f64> {
    let size = controller_of(agent, controller).borrow().size;
    let Some(size) = size else {
        return Ok(1.0);
    };
    match strategy::size_of(agent, size, chunk) {
        Ok(size) => Ok(size),
        Err(Abrupt::Throw(error)) => {
            controller_error_if_needed(agent, controller, error)?;
            Ok(1.0)
        }
        Err(other) => Err(other),
    }
}

fn controller_desired_size(agent: &Agent, controller: Value) -> f64 {
    let state = controller_of(agent, controller);
    let state = state.borrow();
    state.high_water_mark - state.queue_total
}

/// The controller of a writable stream.
pub(super) fn controller_of_stream(agent: &Agent, stream: Value) -> Value {
    stream_state(agent, stream).map_or(Value::UNDEFINED, |state| state.borrow().controller)
}

fn dequeue(state: &mut Controller) {
    if let Some(Entry::Chunk(_, size)) = state.queue.pop_front() {
        state.queue_total = super::subtract_size(state.queue_total, size);
    }
}

fn process_close(agent: &mut Agent, controller: Value) -> JsResult<()> {
    let state = controller_of(agent, controller);
    let stream = state.borrow().stream;
    {
        let stream_state = stream_of(agent, stream);
        let mut stream_state = stream_state.borrow_mut();
        stream_state.in_flight_close =
            std::mem::replace(&mut stream_state.close_request, Value::UNDEFINED);
    }
    let close = {
        let mut state = state.borrow_mut();
        dequeue(&mut state);
        state.close
    };
    let promise = close.call(agent, &[])?;
    clear_algorithms(&mut state.borrow_mut());
    upon(
        agent,
        Value::object(promise),
        Some(close_fulfilled),
        Some(close_rejected),
        &[stream],
    )
}

fn close_fulfilled(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let stream = agent.host_capture(0);
    finish_in_flight_close(agent, stream)?;
    Ok(Value::UNDEFINED)
}

fn close_rejected(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let stream = agent.host_capture(0);
    finish_in_flight_close_with_error(agent, stream, arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

fn process_write(agent: &mut Agent, controller: Value, chunk: Value) -> JsResult<()> {
    let state = controller_of(agent, controller);
    let stream = state.borrow().stream;
    {
        let stream_state = stream_of(agent, stream);
        let mut stream_state = stream_state.borrow_mut();
        stream_state.in_flight_write = stream_state
            .write_requests
            .pop_front()
            .unwrap_or(Value::UNDEFINED);
    }
    let write = state.borrow().write;
    let promise = write.call(agent, &[chunk, controller])?;
    upon(
        agent,
        Value::object(promise),
        Some(write_fulfilled),
        Some(write_rejected),
        &[controller],
    )
}

fn write_fulfilled(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let controller = agent.host_capture(0);
    let stream = controller_of(agent, controller).borrow().stream;
    finish_in_flight_write(agent, stream)?;
    let current = stream_of(agent, stream).borrow().state;
    dequeue(&mut controller_of(agent, controller).borrow_mut());
    if !close_queued_or_in_flight(agent, stream) && current == State::Writable {
        let backpressure = get_backpressure(agent, controller);
        update_backpressure(agent, stream, backpressure)?;
    }
    advance_queue_if_needed(agent, controller)?;
    Ok(Value::UNDEFINED)
}

fn write_rejected(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let controller = agent.host_capture(0);
    let stream = controller_of(agent, controller).borrow().stream;
    if stream_of(agent, stream).borrow().state == State::Writable {
        clear_algorithms(&mut controller_of(agent, controller).borrow_mut());
    }
    finish_in_flight_write_with_error(agent, stream, arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

fn controller_write(agent: &mut Agent, controller: Value, chunk: Value, size: f64) -> JsResult<()> {
    if !super::is_valid_size(size) {
        let error = agent.new_error(
            rustic_js::runtime::ErrorKind::RangeError,
            "the chunk size must be a finite, non-negative number",
        )?;
        controller_error_if_needed(agent, controller, error)?;
        return Ok(());
    }
    let stream = {
        let state = controller_of(agent, controller);
        let mut state = state.borrow_mut();
        state
            .queue
            .try_reserve(1)
            .map_err(|_| Abrupt::OutOfMemory)?;
        state.queue.push_back(Entry::Chunk(chunk, size));
        state.queue_total += size;
        state.stream
    };
    let current = stream_of(agent, stream).borrow().state;
    if !close_queued_or_in_flight(agent, stream) && current == State::Writable {
        let backpressure = get_backpressure(agent, controller);
        update_backpressure(agent, stream, backpressure)?;
    }
    advance_queue_if_needed(agent, controller)
}
