//! Readable streams (Streams §4): `ReadableStream`, the default reader and
//! controller, the generic reader operations shared with BYOB readers,
//! default teeing, `ReadableStream.from()` and async iteration.

use std::collections::VecDeque;

use rustic_js::runtime::{
    Abrupt, Agent, JsResult, NativeFn, PropertyDescriptor, PropertyKey, Value,
};

use super::byte;
use super::strategy;
use super::{
    arg, callback_member, find, iter_result, mark_handled, member, method_algorithm, new_branded,
    new_object, new_promise, reject, rejected, resolve, resolved, this, transform,
    type_error_value, upon, Algorithm, Sized, Trace,
};

pub(super) const STREAM: &str = "ReadableStream";
pub(super) const DEFAULT_READER: &str = "ReadableStreamDefaultReader";
pub(super) const DEFAULT_CONTROLLER: &str = "ReadableStreamDefaultController";
const ITERATOR: &str = "ReadableStream async iterator";
const TEE: &str = "ReadableStream tee state";
const FROM: &str = "ReadableStream from-iterable state";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    Readable,
    Closed,
    Errored,
}

pub(super) struct Stream {
    pub(super) state: State,
    pub(super) stored_error: Value,
    pub(super) disturbed: bool,
    pub(super) reader: Value,
    pub(super) controller: Value,
    pub(super) byte: bool,
}

impl Trace for Stream {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.stored_error);
        visit(self.reader);
        visit(self.controller);
    }
}

/// Native read request or read-into request steps.
#[derive(Clone, Copy, Debug)]
pub(super) struct Steps {
    pub(super) chunk: NativeFn,
    pub(super) close: NativeFn,
    pub(super) error: NativeFn,
    pub(super) data: Value,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Request {
    /// `read()` on a reader: settle the promise with an iterator result.
    Promise(Value),
    /// Internal steps (tee, pipes, iteration, Fetch body reads).
    Steps(Steps),
}

impl Request {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        match self {
            Request::Promise(promise) => visit(*promise),
            Request::Steps(steps) => visit(steps.data),
        }
    }

    pub(super) fn chunk(self, agent: &mut Agent, chunk: Value) -> JsResult<()> {
        match self {
            Request::Promise(promise) => {
                let result = iter_result(agent, chunk, false)?;
                resolve(agent, promise, result)
            }
            Request::Steps(steps) => (steps.chunk)(agent, steps.data, &[chunk]).map(drop),
        }
    }

    pub(super) fn close(self, agent: &mut Agent, chunk: Value) -> JsResult<()> {
        match self {
            Request::Promise(promise) => {
                let result = iter_result(agent, chunk, true)?;
                resolve(agent, promise, result)
            }
            Request::Steps(steps) => (steps.close)(agent, steps.data, &[chunk]).map(drop),
        }
    }

    pub(super) fn error(self, agent: &mut Agent, error: Value) -> JsResult<()> {
        match self {
            Request::Promise(promise) => {
                reject(agent, promise, error);
                Ok(())
            }
            Request::Steps(steps) => (steps.error)(agent, steps.data, &[error]).map(drop),
        }
    }
}

pub(super) struct Reader {
    pub(super) stream: Value,
    pub(super) closed: Value,
    pub(super) byob: bool,
    pub(super) requests: VecDeque<Request>,
}

impl Trace for Reader {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.stream);
        visit(self.closed);
        for request in &self.requests {
            request.trace(visit);
        }
    }
}

pub(super) struct DefaultController {
    pub(super) stream: Value,
    pub(super) queue: VecDeque<Sized>,
    pub(super) queue_total: f64,
    pub(super) started: bool,
    pub(super) close_requested: bool,
    pub(super) pull_again: bool,
    pub(super) pulling: bool,
    pub(super) high_water_mark: f64,
    pub(super) size: Value,
    pub(super) pull: Algorithm,
    pub(super) cancel: Algorithm,
}

impl Trace for DefaultController {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.stream);
        visit(self.size);
        for entry in &self.queue {
            visit(entry.value);
        }
        self.pull.trace(visit);
        self.cancel.trace(visit);
    }
}

type Shared<T> = std::rc::Rc<std::cell::RefCell<T>>;

pub(super) fn stream_state(agent: &Agent, stream: Value) -> Option<Shared<Stream>> {
    find(agent, stream, STREAM)
}

fn stream_of(agent: &mut Agent, stream: Value) -> JsResult<Shared<Stream>> {
    this(agent, stream, STREAM)
}

pub(super) fn reader_state(agent: &Agent, reader: Value) -> Option<Shared<Reader>> {
    find(agent, reader, DEFAULT_READER).or_else(|| find(agent, reader, byte::BYOB_READER))
}

fn default_controller(agent: &Agent, controller: Value) -> Option<Shared<DefaultController>> {
    find(agent, controller, DEFAULT_CONTROLLER)
}

/// Install `ReadableStream`, its default reader and controller.
pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    super::install_plain(
        agent,
        STREAM,
        construct,
        0,
        &[("locked", "get locked", locked)],
        &[
            ("cancel", cancel, 0),
            ("getReader", get_reader, 0),
            ("pipeThrough", super::pipe::pipe_through, 1),
            ("pipeTo", super::pipe::pipe_to, 1),
            ("tee", tee, 0),
        ],
    )?;
    super::define_static(agent, STREAM, "from", from, 1)?;
    install_iteration(agent)?;
    super::install_plain(
        agent,
        DEFAULT_READER,
        construct_default_reader,
        1,
        &[("closed", "get closed", reader_closed)],
        &[
            ("read", default_read, 0),
            ("releaseLock", default_release_lock, 0),
            ("cancel", reader_cancel, 0),
        ],
    )?;
    super::install_plain(
        agent,
        DEFAULT_CONTROLLER,
        super::super::illegal_constructor,
        0,
        &[("desiredSize", "get desiredSize", controller_desired_size)],
        &[
            ("close", controller_close, 0),
            ("enqueue", controller_enqueue, 0),
            ("error", controller_error, 0),
        ],
    )
}

// ---- construction -----------------------------------------------------------

fn new_stream_state() -> Stream {
    Stream {
        state: State::Readable,
        stored_error: Value::UNDEFINED,
        disturbed: false,
        reader: Value::UNDEFINED,
        controller: Value::UNDEFINED,
        byte: false,
    }
}

/// `InitializeReadableStream` on a new object with `prototype`.
pub(super) fn allocate_stream(
    agent: &mut Agent,
    prototype: Option<rustic_js::runtime::ObjectId>,
) -> JsResult<Value> {
    match prototype {
        Some(prototype) => new_object(agent, STREAM, prototype, new_stream_state()),
        None => new_branded(agent, STREAM, new_stream_state()),
    }
}

fn construct(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(target) = agent.new_target() else {
        return agent.type_error("ReadableStream requires construction");
    };
    // `optional object underlyingSource`: only a missing argument (or
    // undefined) means "no source"; null is not an object.
    let source = arg(args, 0);
    if source != Value::UNDEFINED && source.as_object().is_none() {
        return agent.type_error("the underlying source must be an object");
    }
    let strategy = strategy::convert(agent, arg(args, 1))?;
    let source = if source == Value::UNDEFINED {
        Value::NULL
    } else {
        source
    };
    let dictionary = SourceDictionary::convert(agent, source)?;
    let prototype = agent.host_prototype_from_new_target(STREAM, target)?;
    let stream = allocate_stream(agent, Some(prototype))?;
    super::rooted(agent, stream, |agent| {
        if dictionary.bytes {
            if strategy.size != Value::UNDEFINED {
                return super::range_error(agent, "a byte stream cannot have a size strategy");
            }
            let high_water_mark = strategy::high_water_mark(agent, &strategy, 0.0)?;
            byte::set_up_from_source(agent, stream, source, &dictionary, high_water_mark)?;
        } else {
            let size = strategy.size;
            let high_water_mark = strategy::high_water_mark(agent, &strategy, 1.0)?;
            set_up_default_from_source(agent, stream, source, &dictionary, high_water_mark, size)?;
        }
        Ok(stream)
    })
}

/// The converted `UnderlyingSource` dictionary (members in order).
pub(super) struct SourceDictionary {
    pub(super) auto_allocate_chunk_size: Option<u64>,
    pub(super) cancel: Value,
    pub(super) pull: Value,
    pub(super) start: Value,
    pub(super) bytes: bool,
}

impl SourceDictionary {
    fn convert(agent: &mut Agent, source: Value) -> JsResult<Self> {
        let auto = member(agent, source, "autoAllocateChunkSize")?;
        let auto_allocate_chunk_size = if auto == Value::UNDEFINED {
            None
        } else {
            Some(crate::webidl::to_unsigned_long_long_enforce(agent, auto)?)
        };
        let cancel = callback_member(agent, source, "cancel")?;
        let pull = callback_member(agent, source, "pull")?;
        let start = callback_member(agent, source, "start")?;
        let kind = member(agent, source, "type")?;
        let bytes = if kind == Value::UNDEFINED {
            false
        } else {
            let kind = crate::webidl::to_usv_string(agent, kind)?;
            if kind != "bytes" {
                return agent.type_error("the underlying source type must be \"bytes\"");
            }
            true
        };
        Ok(Self {
            auto_allocate_chunk_size,
            cancel,
            pull,
            start,
            bytes,
        })
    }
}

fn set_up_default_from_source(
    agent: &mut Agent,
    stream: Value,
    source: Value,
    dictionary: &SourceDictionary,
    high_water_mark: f64,
    size: Value,
) -> JsResult<()> {
    let controller = new_default_controller(agent, stream)?;
    let start = method_algorithm(source, dictionary.start);
    let pull = method_algorithm(source, dictionary.pull);
    let cancel = method_algorithm(source, dictionary.cancel);
    set_up_default_controller(
        agent,
        stream,
        controller,
        start,
        pull,
        cancel,
        high_water_mark,
        size,
    )
}

fn new_default_controller(agent: &mut Agent, stream: Value) -> JsResult<Value> {
    new_branded(
        agent,
        DEFAULT_CONTROLLER,
        DefaultController {
            stream,
            queue: VecDeque::new(),
            queue_total: 0.0,
            started: false,
            close_requested: false,
            pull_again: false,
            pulling: false,
            high_water_mark: 0.0,
            size: Value::UNDEFINED,
            pull: Algorithm::Noop,
            cancel: Algorithm::Noop,
        },
    )
}

/// Run a start algorithm: the method's result, not yet a promise.
pub(super) fn call_start(
    agent: &mut Agent,
    start: Algorithm,
    controller: Value,
) -> JsResult<Value> {
    match start {
        Algorithm::Noop => Ok(Value::UNDEFINED),
        Algorithm::Method { target, method } => agent.call(method, target, &[controller]),
        Algorithm::Native { run, data } => run(agent, data, &[controller]),
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "the Streams abstract operation's parameters"
)]
fn set_up_default_controller(
    agent: &mut Agent,
    stream: Value,
    controller: Value,
    start: Algorithm,
    pull: Algorithm,
    cancel: Algorithm,
    high_water_mark: f64,
    size: Value,
) -> JsResult<()> {
    {
        let state = default_controller(agent, controller).expect("a new controller");
        let mut state = state.borrow_mut();
        state.high_water_mark = high_water_mark;
        state.size = size;
        state.pull = pull;
        state.cancel = cancel;
    }
    stream_of(agent, stream)?.borrow_mut().controller = controller;
    let start_result = call_start(agent, start, controller)?;
    let start_promise = resolved(agent, start_result)?;
    upon(
        agent,
        start_promise,
        Some(default_started),
        Some(default_start_failed),
        &[controller],
    )
}

fn default_started(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let controller = agent.host_capture(0);
    if let Some(state) = default_controller(agent, controller) {
        state.borrow_mut().started = true;
    }
    call_pull_if_needed(agent, controller)?;
    Ok(Value::UNDEFINED)
}

fn default_start_failed(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let controller = agent.host_capture(0);
    controller_error_steps(agent, controller, arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

/// `CreateReadableStream` for internal sources.
pub(super) fn create_readable(
    agent: &mut Agent,
    start: Algorithm,
    pull: Algorithm,
    cancel: Algorithm,
    high_water_mark: f64,
    size: Value,
) -> JsResult<Value> {
    let stream = allocate_stream(agent, None)?;
    super::rooted(agent, stream, |agent| {
        let controller = new_default_controller(agent, stream)?;
        set_up_default_controller(
            agent,
            stream,
            controller,
            start,
            pull,
            cancel,
            high_water_mark,
            size,
        )?;
        Ok(stream)
    })
}

// ---- stream-level operations -----------------------------------------------

pub(super) fn is_locked(agent: &Agent, stream: Value) -> bool {
    stream_state(agent, stream).is_some_and(|state| state.borrow().reader != Value::UNDEFINED)
}

/// Whether a stream is a `ReadableStream` that is locked.
pub(crate) fn readable_is_locked(agent: &Agent, stream: Value) -> bool {
    is_locked(agent, stream)
}

/// Whether a stream has been read from or canceled.
pub(crate) fn readable_is_disturbed(agent: &Agent, stream: Value) -> bool {
    stream_state(agent, stream).is_some_and(|state| state.borrow().disturbed)
}

/// Whether `value` is a `ReadableStream` in the readable state.
pub(super) fn readable_is_readable(agent: &Agent, stream: Value) -> bool {
    stream_state(agent, stream).is_some_and(|state| state.borrow().state == State::Readable)
}

/// Lock a body stream and mark it disturbed when its owner consumes the
/// bytes directly (Fetch "consume body" when nothing has read the stream
/// yet): later readers see a locked, used stream.
pub(crate) fn mark_consumed(agent: &mut Agent, stream: Value) -> JsResult<()> {
    if stream_state(agent, stream).is_none() || is_locked(agent, stream) {
        return Ok(());
    }
    acquire_default_reader(agent, stream)?;
    if let Some(state) = stream_state(agent, stream) {
        state.borrow_mut().disturbed = true;
    }
    Ok(())
}

/// `ReadableStreamCancel(stream, reason)`.
pub(super) fn cancel_stream(agent: &mut Agent, stream: Value, reason: Value) -> JsResult<Value> {
    let state = stream_of(agent, stream)?;
    let (current, stored_error) = {
        let mut state = state.borrow_mut();
        state.disturbed = true;
        (state.state, state.stored_error)
    };
    match current {
        State::Closed => return resolved(agent, Value::UNDEFINED),
        State::Errored => return rejected(agent, stored_error),
        State::Readable => {}
    }
    close_stream(agent, stream)?;
    let (reader, controller, byte) = {
        let state = state.borrow();
        (state.reader, state.controller, state.byte)
    };
    if let Some(reader) = reader_state(agent, reader) {
        let requests = if reader.borrow().byob {
            std::mem::take(&mut reader.borrow_mut().requests)
        } else {
            VecDeque::new()
        };
        for request in requests {
            request.close(agent, Value::UNDEFINED)?;
        }
    }
    let source_cancel = if byte {
        byte::cancel_steps(agent, controller, reason)?
    } else {
        default_cancel_steps(agent, controller, reason)?
    };
    transform(agent, source_cancel, Some(return_undefined), None, &[])
}

pub(super) fn return_undefined(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::UNDEFINED)
}

/// `ReadableStreamClose(stream)`.
pub(super) fn close_stream(agent: &mut Agent, stream: Value) -> JsResult<()> {
    let state = stream_of(agent, stream)?;
    let reader = {
        let mut state = state.borrow_mut();
        state.state = State::Closed;
        state.reader
    };
    let Some(reader_state) = reader_state(agent, reader) else {
        return Ok(());
    };
    let (closed, requests) = {
        let mut reader = reader_state.borrow_mut();
        let requests = if reader.byob {
            VecDeque::new()
        } else {
            std::mem::take(&mut reader.requests)
        };
        (reader.closed, requests)
    };
    resolve(agent, closed, Value::UNDEFINED)?;
    for request in requests {
        request.close(agent, Value::UNDEFINED)?;
    }
    Ok(())
}

/// `ReadableStreamError(stream, e)`.
pub(super) fn error_stream(agent: &mut Agent, stream: Value, error: Value) -> JsResult<()> {
    let state = stream_of(agent, stream)?;
    let reader = {
        let mut state = state.borrow_mut();
        state.state = State::Errored;
        state.stored_error = error;
        state.reader
    };
    let Some(reader_state) = reader_state(agent, reader) else {
        return Ok(());
    };
    let (closed, requests) = {
        let mut reader = reader_state.borrow_mut();
        (reader.closed, std::mem::take(&mut reader.requests))
    };
    reject(agent, closed, error);
    mark_handled(agent, closed);
    for request in requests {
        request.error(agent, error)?;
    }
    Ok(())
}

pub(super) fn add_read_request(agent: &mut Agent, stream: Value, request: Request) -> JsResult<()> {
    let reader = stream_of(agent, stream)?.borrow().reader;
    if let Some(reader) = reader_state(agent, reader) {
        let mut reader = reader.borrow_mut();
        reader
            .requests
            .try_reserve(1)
            .map_err(|_| Abrupt::OutOfMemory)?;
        reader.requests.push_back(request);
    }
    Ok(())
}

/// `ReadableStreamFulfillReadRequest(stream, chunk, done)`.
pub(super) fn fulfill_read_request(
    agent: &mut Agent,
    stream: Value,
    chunk: Value,
    done: bool,
) -> JsResult<()> {
    let reader = stream_of(agent, stream)?.borrow().reader;
    let Some(reader) = reader_state(agent, reader) else {
        return Ok(());
    };
    let request = reader.borrow_mut().requests.pop_front();
    match request {
        Some(request) if done => request.close(agent, Value::UNDEFINED),
        Some(request) => request.chunk(agent, chunk),
        None => Ok(()),
    }
}

pub(super) fn num_read_requests(agent: &Agent, stream: Value) -> usize {
    let Some(stream) = stream_state(agent, stream) else {
        return 0;
    };
    let reader = stream.borrow().reader;
    reader_state(agent, reader).map_or(0, |reader| reader.borrow().requests.len())
}

pub(super) fn has_default_reader(agent: &Agent, stream: Value) -> bool {
    let Some(stream) = stream_state(agent, stream) else {
        return false;
    };
    let reader = stream.borrow().reader;
    reader_state(agent, reader).is_some_and(|reader| !reader.borrow().byob)
}

// ---- readers ------------------------------------------------------------------

/// `ReadableStreamReaderGenericInitialize(reader, stream)`.
pub(super) fn reader_initialize(agent: &mut Agent, reader: Value, stream: Value) -> JsResult<()> {
    let state = stream_of(agent, stream)?;
    let (current, stored_error) = {
        let mut state = state.borrow_mut();
        state.reader = reader;
        (state.state, state.stored_error)
    };
    let closed = match current {
        State::Readable => new_promise(agent)?,
        State::Closed => resolved(agent, Value::UNDEFINED)?,
        State::Errored => {
            let promise = rejected(agent, stored_error)?;
            mark_handled(agent, promise);
            promise
        }
    };
    if let Some(reader) = reader_state(agent, reader) {
        let mut reader = reader.borrow_mut();
        reader.stream = stream;
        reader.closed = closed;
    }
    Ok(())
}

/// `ReadableStreamReaderGenericRelease(reader)`.
pub(super) fn reader_release(agent: &mut Agent, reader: Value) -> JsResult<()> {
    let Some(reader_state) = reader_state(agent, reader) else {
        return Ok(());
    };
    let (stream, closed) = {
        let reader = reader_state.borrow();
        (reader.stream, reader.closed)
    };
    let state = stream_of(agent, stream)?;
    let (readable, controller, byte) = {
        let state = state.borrow();
        (state.state == State::Readable, state.controller, state.byte)
    };
    let error = type_error_value(agent, "the reader's lock was released")?;
    let closed = if readable {
        reject(agent, closed, error);
        closed
    } else {
        let promise = rejected(agent, error)?;
        reader_state.borrow_mut().closed = promise;
        promise
    };
    mark_handled(agent, closed);
    if byte {
        byte::release_steps(agent, controller)?;
    }
    state.borrow_mut().reader = Value::UNDEFINED;
    reader_state.borrow_mut().stream = Value::UNDEFINED;
    Ok(())
}

/// `AcquireReadableStreamDefaultReader(stream)`.
pub(super) fn acquire_default_reader(agent: &mut Agent, stream: Value) -> JsResult<Value> {
    let reader = new_branded(
        agent,
        DEFAULT_READER,
        Reader {
            stream: Value::UNDEFINED,
            closed: Value::UNDEFINED,
            byob: false,
            requests: VecDeque::new(),
        },
    )?;
    set_up_default_reader(agent, reader, stream)?;
    Ok(reader)
}

fn set_up_default_reader(agent: &mut Agent, reader: Value, stream: Value) -> JsResult<()> {
    if is_locked(agent, stream) {
        return agent.type_error("the stream is already locked to a reader");
    }
    reader_initialize(agent, reader, stream)
}

fn construct_default_reader(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(target) = agent.new_target() else {
        return agent.type_error("ReadableStreamDefaultReader requires construction");
    };
    let stream = arg(args, 0);
    stream_of(agent, stream)?;
    let prototype = agent.host_prototype_from_new_target(DEFAULT_READER, target)?;
    let reader = new_object(
        agent,
        DEFAULT_READER,
        prototype,
        Reader {
            stream: Value::UNDEFINED,
            closed: Value::UNDEFINED,
            byob: false,
            requests: VecDeque::new(),
        },
    )?;
    set_up_default_reader(agent, reader, stream)?;
    Ok(reader)
}

/// `ReadableStreamDefaultReaderRead(reader, readRequest)`.
pub(super) fn default_reader_read(
    agent: &mut Agent,
    reader: Value,
    request: Request,
) -> JsResult<()> {
    let stream = reader_state(agent, reader).map_or(Value::UNDEFINED, |r| r.borrow().stream);
    let state = stream_of(agent, stream)?;
    let (current, stored_error, controller, byte) = {
        let mut state = state.borrow_mut();
        state.disturbed = true;
        (
            state.state,
            state.stored_error,
            state.controller,
            state.byte,
        )
    };
    match current {
        State::Closed => request.close(agent, Value::UNDEFINED),
        State::Errored => request.error(agent, stored_error),
        State::Readable if byte => byte::pull_steps(agent, controller, request),
        State::Readable => default_pull_steps(agent, controller, request),
    }
}

/// `ReadableStreamDefaultReaderRelease(reader)`.
pub(super) fn default_reader_release(agent: &mut Agent, reader: Value) -> JsResult<()> {
    reader_release(agent, reader)?;
    let error = type_error_value(agent, "the reader's lock was released")?;
    error_read_requests(agent, reader, error)
}

fn error_read_requests(agent: &mut Agent, reader: Value, error: Value) -> JsResult<()> {
    let Some(state) = reader_state(agent, reader) else {
        return Ok(());
    };
    let requests = std::mem::take(&mut state.borrow_mut().requests);
    for request in requests {
        request.error(agent, error)?;
    }
    Ok(())
}

fn reader_this(
    agent: &mut Agent,
    reader: Value,
) -> JsResult<std::rc::Rc<std::cell::RefCell<Reader>>> {
    this(agent, reader, DEFAULT_READER)
}

/// The `closed` getter shared by both reader kinds.
pub(super) fn reader_closed(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    match reader_state(agent, receiver) {
        Some(state) => Ok(state.borrow().closed),
        None => {
            let error = type_error_value(agent, "expected a stream reader")?;
            rejected(agent, error)
        }
    }
}

/// `cancel()` shared by both reader kinds.
pub(super) fn reader_cancel(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let Some(state) = reader_state(agent, receiver) else {
        let error = type_error_value(agent, "expected a stream reader")?;
        return rejected(agent, error);
    };
    let stream = state.borrow().stream;
    if stream == Value::UNDEFINED {
        let error = type_error_value(agent, "the reader has no stream")?;
        return rejected(agent, error);
    }
    cancel_stream(agent, stream, arg(args, 0))
}

fn default_read(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let Some(state) = find::<Reader>(agent, receiver, DEFAULT_READER) else {
        let error = type_error_value(agent, "expected a ReadableStreamDefaultReader")?;
        return rejected(agent, error);
    };
    if state.borrow().stream == Value::UNDEFINED {
        let error = type_error_value(agent, "the reader has no stream")?;
        return rejected(agent, error);
    }
    let promise = new_promise(agent)?;
    default_reader_read(agent, receiver, Request::Promise(promise))?;
    Ok(promise)
}

fn default_release_lock(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let state = reader_this(agent, receiver)?;
    if state.borrow().stream == Value::UNDEFINED {
        return Ok(Value::UNDEFINED);
    }
    default_reader_release(agent, receiver)?;
    Ok(Value::UNDEFINED)
}

// ---- default controller -----------------------------------------------------

fn controller_this(agent: &mut Agent, value: Value) -> JsResult<Shared<DefaultController>> {
    this(agent, value, DEFAULT_CONTROLLER)
}

fn stream_status(agent: &Agent, stream: Value) -> State {
    stream_state(agent, stream).map_or(State::Closed, |state| state.borrow().state)
}

/// `ReadableStreamDefaultControllerCanCloseOrEnqueue`.
pub(super) fn can_close_or_enqueue(agent: &Agent, controller: Value) -> bool {
    let Some(state) = default_controller(agent, controller) else {
        return false;
    };
    let state = state.borrow();
    !state.close_requested && stream_status(agent, state.stream) == State::Readable
}

/// `ReadableStreamDefaultControllerGetDesiredSize`.
pub(super) fn desired_size(agent: &Agent, controller: Value) -> Option<f64> {
    let state = default_controller(agent, controller)?;
    let state = state.borrow();
    match stream_status(agent, state.stream) {
        State::Errored => None,
        State::Closed => Some(0.0),
        State::Readable => Some(state.high_water_mark - state.queue_total),
    }
}

fn should_call_pull(agent: &Agent, controller: Value) -> bool {
    if !can_close_or_enqueue(agent, controller) {
        return false;
    }
    let Some(state) = default_controller(agent, controller) else {
        return false;
    };
    let (started, stream) = {
        let state = state.borrow();
        (state.started, state.stream)
    };
    if !started {
        return false;
    }
    if is_locked(agent, stream) && num_read_requests(agent, stream) > 0 {
        return true;
    }
    desired_size(agent, controller).is_some_and(|size| size > 0.0)
}

/// `ReadableStreamDefaultControllerHasBackpressure`.
pub(super) fn has_backpressure(agent: &Agent, controller: Value) -> bool {
    !should_call_pull(agent, controller)
}

pub(super) fn call_pull_if_needed(agent: &mut Agent, controller: Value) -> JsResult<()> {
    if !should_call_pull(agent, controller) {
        return Ok(());
    }
    let Some(state) = default_controller(agent, controller) else {
        return Ok(());
    };
    let pull = {
        let mut state = state.borrow_mut();
        if state.pulling {
            state.pull_again = true;
            return Ok(());
        }
        state.pulling = true;
        state.pull
    };
    let promise = pull.call(agent, &[controller])?;
    upon(
        agent,
        Value::object(promise),
        Some(pull_fulfilled),
        Some(pull_rejected),
        &[controller],
    )
}

fn pull_fulfilled(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let controller = agent.host_capture(0);
    let again = {
        let Some(state) = default_controller(agent, controller) else {
            return Ok(Value::UNDEFINED);
        };
        let mut state = state.borrow_mut();
        state.pulling = false;
        std::mem::take(&mut state.pull_again)
    };
    if again {
        call_pull_if_needed(agent, controller)?;
    }
    Ok(Value::UNDEFINED)
}

fn pull_rejected(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let controller = agent.host_capture(0);
    controller_error_steps(agent, controller, arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

fn clear_algorithms(state: &mut DefaultController) {
    state.pull = Algorithm::Noop;
    state.cancel = Algorithm::Noop;
    state.size = Value::UNDEFINED;
}

/// `ReadableStreamDefaultControllerClose`.
pub(super) fn controller_close_steps(agent: &mut Agent, controller: Value) -> JsResult<()> {
    if !can_close_or_enqueue(agent, controller) {
        return Ok(());
    }
    let Some(state) = default_controller(agent, controller) else {
        return Ok(());
    };
    let (stream, empty) = {
        let mut state = state.borrow_mut();
        state.close_requested = true;
        let empty = state.queue.is_empty();
        if empty {
            clear_algorithms(&mut state);
        }
        (state.stream, empty)
    };
    if empty {
        close_stream(agent, stream)?;
    }
    Ok(())
}

/// `ReadableStreamDefaultControllerEnqueue`.
pub(super) fn controller_enqueue_steps(
    agent: &mut Agent,
    controller: Value,
    chunk: Value,
) -> JsResult<()> {
    if !can_close_or_enqueue(agent, controller) {
        return Ok(());
    }
    let Some(state) = default_controller(agent, controller) else {
        return Ok(());
    };
    let (stream, size) = {
        let state = state.borrow();
        (state.stream, state.size)
    };
    if is_locked(agent, stream) && num_read_requests(agent, stream) > 0 {
        fulfill_read_request(agent, stream, chunk, false)?;
    } else {
        let chunk_size = match strategy::size_of(agent, size, chunk) {
            Ok(size) => size,
            Err(Abrupt::Throw(error)) => {
                controller_error_steps(agent, controller, error)?;
                return Err(Abrupt::Throw(error));
            }
            Err(other) => return Err(other),
        };
        if !super::is_valid_size(chunk_size) {
            let error = agent.new_error(
                rustic_js::runtime::ErrorKind::RangeError,
                "the chunk size must be a finite, non-negative number",
            )?;
            controller_error_steps(agent, controller, error)?;
            return Err(Abrupt::Throw(error));
        }
        let mut state = state.borrow_mut();
        state
            .queue
            .try_reserve(1)
            .map_err(|_| Abrupt::OutOfMemory)?;
        state.queue.push_back(Sized {
            value: chunk,
            size: chunk_size,
        });
        state.queue_total += chunk_size;
    }
    call_pull_if_needed(agent, controller)
}

/// `ReadableStreamDefaultControllerError`.
pub(super) fn controller_error_steps(
    agent: &mut Agent,
    controller: Value,
    error: Value,
) -> JsResult<()> {
    let Some(state) = default_controller(agent, controller) else {
        return byte::controller_error(agent, controller, error);
    };
    let stream = state.borrow().stream;
    if stream_status(agent, stream) != State::Readable {
        return Ok(());
    }
    {
        let mut state = state.borrow_mut();
        state.queue.clear();
        state.queue_total = 0.0;
        clear_algorithms(&mut state);
    }
    error_stream(agent, stream, error)
}

fn default_cancel_steps(agent: &mut Agent, controller: Value, reason: Value) -> JsResult<Value> {
    let Some(state) = default_controller(agent, controller) else {
        return resolved(agent, Value::UNDEFINED);
    };
    let cancel = {
        let mut state = state.borrow_mut();
        state.queue.clear();
        state.queue_total = 0.0;
        state.cancel
    };
    let result = cancel.call(agent, &[reason])?;
    clear_algorithms(&mut state.borrow_mut());
    Ok(Value::object(result))
}

fn default_pull_steps(agent: &mut Agent, controller: Value, request: Request) -> JsResult<()> {
    let Some(state) = default_controller(agent, controller) else {
        return Ok(());
    };
    let (stream, chunk, close) = {
        let mut state = state.borrow_mut();
        let stream = state.stream;
        match state.queue.pop_front() {
            Some(entry) => {
                state.queue_total = super::subtract_size(state.queue_total, entry.size);
                let close = state.close_requested && state.queue.is_empty();
                if close {
                    clear_algorithms(&mut state);
                }
                (stream, Some(entry.value), close)
            }
            None => (stream, None, false),
        }
    };
    match chunk {
        Some(chunk) => {
            if close {
                close_stream(agent, stream)?;
            } else {
                call_pull_if_needed(agent, controller)?;
            }
            request.chunk(agent, chunk)
        }
        None => {
            add_read_request(agent, stream, request)?;
            call_pull_if_needed(agent, controller)
        }
    }
}

fn controller_desired_size(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    controller_this(agent, receiver)?;
    Ok(desired_size(agent, receiver).map_or(Value::NULL, Value::number))
}

fn controller_close(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    controller_this(agent, receiver)?;
    if !can_close_or_enqueue(agent, receiver) {
        return agent.type_error("the stream cannot be closed");
    }
    controller_close_steps(agent, receiver)?;
    Ok(Value::UNDEFINED)
}

fn controller_enqueue(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    controller_this(agent, receiver)?;
    if !can_close_or_enqueue(agent, receiver) {
        return agent.type_error("the stream cannot be enqueued to");
    }
    controller_enqueue_steps(agent, receiver, arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

fn controller_error(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    controller_this(agent, receiver)?;
    controller_error_steps(agent, receiver, arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

// ---- ReadableStream methods -------------------------------------------------

fn locked(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    stream_of(agent, receiver)?;
    Ok(Value::boolean(is_locked(agent, receiver)))
}

fn cancel(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    if stream_state(agent, receiver).is_none() {
        let error = type_error_value(agent, "expected a ReadableStream")?;
        return rejected(agent, error);
    }
    if is_locked(agent, receiver) {
        let error = type_error_value(agent, "cannot cancel a locked stream")?;
        return rejected(agent, error);
    }
    cancel_stream(agent, receiver, arg(args, 0))
}

fn get_reader(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    stream_of(agent, receiver)?;
    let options = super::dictionary(agent, arg(args, 0), "the reader options")?;
    let mode = member(agent, options, "mode")?;
    if mode == Value::UNDEFINED {
        return acquire_default_reader(agent, receiver);
    }
    let mode = crate::webidl::to_usv_string(agent, mode)?;
    if mode != "byob" {
        return agent.type_error("the reader mode must be \"byob\"");
    }
    byte::acquire_byob_reader(agent, receiver)
}

// ---- tee ------------------------------------------------------------------------

struct Tee {
    stream: Value,
    reader: Value,
    reading: bool,
    read_again: bool,
    clone_for_branch2: bool,
    canceled: [bool; 2],
    reasons: [Value; 2],
    branches: [Value; 2],
    cancel_promise: Value,
}

impl Trace for Tee {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.stream);
        visit(self.reader);
        for value in self.reasons.iter().chain(&self.branches) {
            visit(*value);
        }
        visit(self.cancel_promise);
    }
}

fn tee(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    stream_of(agent, receiver)?;
    let [first, second] = tee_stream(agent, receiver)?;
    let array = agent.create_array_from_list(&[first, second])?;
    Ok(Value::object(array))
}

fn tee_state(agent: &Agent, tee: Value) -> Shared<Tee> {
    find(agent, tee, TEE).expect("tee state")
}

/// `ReadableStreamDefaultTee(stream, false)`.
pub(super) fn default_tee(
    agent: &mut Agent,
    stream: Value,
    clone_for_branch2: bool,
) -> JsResult<[Value; 2]> {
    let reader = acquire_default_reader(agent, stream)?;
    let cancel_promise = new_promise(agent)?;
    let state = super::new_object(
        agent,
        TEE,
        agent.intrinsics.object_prototype,
        Tee {
            stream,
            reader,
            reading: false,
            read_again: false,
            clone_for_branch2,
            canceled: [false, false],
            reasons: [Value::UNDEFINED, Value::UNDEFINED],
            branches: [Value::UNDEFINED, Value::UNDEFINED],
            cancel_promise,
        },
    )?;
    super::rooted(agent, state, |agent| {
        let pull = Algorithm::Native {
            run: tee_pull,
            data: state,
        };
        let first = create_readable(
            agent,
            Algorithm::Noop,
            pull,
            Algorithm::Native {
                run: tee_cancel::<0>,
                data: state,
            },
            1.0,
            Value::UNDEFINED,
        )?;
        tee_state(agent, state).borrow_mut().branches[0] = first;
        let second = create_readable(
            agent,
            Algorithm::Noop,
            pull,
            Algorithm::Native {
                run: tee_cancel::<1>,
                data: state,
            },
            1.0,
            Value::UNDEFINED,
        )?;
        tee_state(agent, state).borrow_mut().branches[1] = second;
        let closed = reader_state(agent, reader).map_or(Value::UNDEFINED, |r| r.borrow().closed);
        upon(agent, closed, None, Some(tee_closed_rejected), &[state])?;
        Ok([first, second])
    })
}

fn tee_pull(agent: &mut Agent, data: Value, _: &[Value]) -> JsResult<Value> {
    let state = tee_state(agent, data);
    let reader = {
        let mut state = state.borrow_mut();
        if state.reading {
            state.read_again = true;
            drop(state);
            return resolved(agent, Value::UNDEFINED);
        }
        state.reading = true;
        state.reader
    };
    default_reader_read(
        agent,
        reader,
        Request::Steps(Steps {
            chunk: tee_chunk,
            close: tee_close,
            error: tee_error,
            data,
        }),
    )?;
    resolved(agent, Value::UNDEFINED)
}

fn tee_chunk(agent: &mut Agent, data: Value, args: &[Value]) -> JsResult<Value> {
    let callback = agent.new_host_closure(tee_chunk_task, "", 1, &[data])?;
    agent.enqueue_microtask(Value::object(callback), arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

fn tee_chunk_task(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let data = agent.host_capture(0);
    let chunk = arg(args, 0);
    let state = tee_state(agent, data);
    let (canceled, branches, clone_for_branch2, stream, cancel_promise) = {
        let mut state = state.borrow_mut();
        state.read_again = false;
        (
            state.canceled,
            state.branches,
            state.clone_for_branch2,
            state.stream,
            state.cancel_promise,
        )
    };
    let chunk1 = chunk;
    let mut chunk2 = chunk;
    if !canceled[1] && clone_for_branch2 {
        match super::super::structured_clone::clone_value(agent, chunk) {
            Ok(cloned) => chunk2 = cloned,
            Err(Abrupt::Throw(err)) => {
                for branch in branches {
                    let controller = controller_of(agent, branch);
                    controller_error_steps(agent, controller, err)?;
                }
                let cancel = cancel_stream(agent, stream, err)?;
                resolve(agent, cancel_promise, cancel)?;
                state.borrow_mut().reading = false;
                return Ok(Value::UNDEFINED);
            }
            Err(other) => return Err(other),
        }
    }
    super::rooted(agent, chunk2, |agent| {
        if !canceled[0] {
            let controller = controller_of(agent, branches[0]);
            controller_enqueue_steps(agent, controller, chunk1)?;
        }
        if !canceled[1] {
            let controller = controller_of(agent, branches[1]);
            controller_enqueue_steps(agent, controller, chunk2)?;
        }
        Ok(())
    })?;
    let again = {
        let mut state = state.borrow_mut();
        state.reading = false;
        state.read_again
    };
    if again {
        tee_pull(agent, data, &[])?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn controller_of(agent: &Agent, stream: Value) -> Value {
    stream_state(agent, stream).map_or(Value::UNDEFINED, |state| state.borrow().controller)
}

fn tee_close(agent: &mut Agent, data: Value, _: &[Value]) -> JsResult<Value> {
    let state = tee_state(agent, data);
    let (canceled, branches, cancel_promise) = {
        let mut state = state.borrow_mut();
        state.reading = false;
        (state.canceled, state.branches, state.cancel_promise)
    };
    for index in 0..2 {
        if !canceled[index] {
            let controller = controller_of(agent, branches[index]);
            controller_close_steps(agent, controller)?;
        }
    }
    if !canceled[0] || !canceled[1] {
        resolve(agent, cancel_promise, Value::UNDEFINED)?;
    }
    Ok(Value::UNDEFINED)
}

fn tee_error(agent: &mut Agent, data: Value, _: &[Value]) -> JsResult<Value> {
    tee_state(agent, data).borrow_mut().reading = false;
    Ok(Value::UNDEFINED)
}

fn tee_cancel<const BRANCH: usize>(
    agent: &mut Agent,
    data: Value,
    args: &[Value],
) -> JsResult<Value> {
    let state = tee_state(agent, data);
    let (both, reasons, stream, cancel_promise) = {
        let mut state = state.borrow_mut();
        state.canceled[BRANCH] = true;
        state.reasons[BRANCH] = arg(args, 0);
        (
            state.canceled[1 - BRANCH],
            state.reasons,
            state.stream,
            state.cancel_promise,
        )
    };
    if both {
        let composite = agent.create_array_from_list(&reasons)?;
        let result = cancel_stream(agent, stream, Value::object(composite))?;
        resolve(agent, cancel_promise, result)?;
    }
    Ok(cancel_promise)
}

fn tee_closed_rejected(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let data = agent.host_capture(0);
    let state = tee_state(agent, data);
    let (branches, canceled, cancel_promise) = {
        let state = state.borrow();
        (state.branches, state.canceled, state.cancel_promise)
    };
    let reason = arg(args, 0);
    for branch in branches {
        let controller = controller_of(agent, branch);
        controller_error_steps(agent, controller, reason)?;
    }
    if !canceled[0] || !canceled[1] {
        resolve(agent, cancel_promise, Value::UNDEFINED)?;
    }
    Ok(Value::UNDEFINED)
}

// ---- ReadableStream.from ---------------------------------------------------------

struct From {
    iterator: Value,
    next: Value,
    stream: Value,
}

impl Trace for From {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.iterator);
        visit(self.next);
        visit(self.stream);
    }
}

fn from(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    // The argument is `any`, but ReadableStreamFromIterable requires an
    // object, so a string is not treated as an iterable of characters.
    if arg(args, 0).as_object().is_none() {
        return agent.type_error("ReadableStream.from requires an iterable object");
    }
    let (iterator, next) = agent.web_async_iterator(arg(args, 0))?;
    let state = super::new_object(
        agent,
        FROM,
        agent.intrinsics.object_prototype,
        From {
            iterator,
            next,
            stream: Value::UNDEFINED,
        },
    )?;
    super::rooted(agent, state, |agent| {
        let stream = create_readable(
            agent,
            Algorithm::Noop,
            Algorithm::Native {
                run: from_pull,
                data: state,
            },
            Algorithm::Native {
                run: from_cancel,
                data: state,
            },
            0.0,
            Value::UNDEFINED,
        )?;
        from_state(agent, state).borrow_mut().stream = stream;
        Ok(stream)
    })
}

fn from_state(agent: &Agent, value: Value) -> Shared<From> {
    find(agent, value, FROM).expect("from state")
}

fn from_pull(agent: &mut Agent, data: Value, _: &[Value]) -> JsResult<Value> {
    let (iterator, next) = {
        let state = from_state(agent, data);
        let state = state.borrow();
        (state.iterator, state.next)
    };
    let result = match agent.call(next, iterator, &[]) {
        Ok(result) => result,
        Err(Abrupt::Throw(error)) => return rejected(agent, error),
        Err(other) => return Err(other),
    };
    let promise = resolved(agent, result)?;
    transform(agent, promise, Some(from_next_result), None, &[data])
}

fn from_next_result(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let data = agent.host_capture(0);
    let result = arg(args, 0);
    let Some(object) = result.as_object() else {
        return agent.type_error("the iterator result is not an object");
    };
    let stream = from_state(agent, data).borrow().stream;
    let controller = controller_of(agent, stream);
    let done = PropertyKey::String(agent.names.done);
    let done = agent.get(object, done)?;
    if agent.to_boolean(done) {
        controller_close_steps(agent, controller)?;
    } else {
        let value = PropertyKey::String(agent.names.value);
        let value = agent.get(object, value)?;
        controller_enqueue_steps(agent, controller, value)?;
    }
    Ok(Value::UNDEFINED)
}

fn from_cancel(agent: &mut Agent, data: Value, args: &[Value]) -> JsResult<Value> {
    let iterator = from_state(agent, data).borrow().iterator;
    let key = agent.heap.key("return")?;
    let method = match agent.get_method(iterator, key) {
        Ok(method) => method,
        Err(Abrupt::Throw(error)) => return rejected(agent, error),
        Err(other) => return Err(other),
    };
    let Some(method) = method else {
        return resolved(agent, Value::UNDEFINED);
    };
    let result = match agent.call(method, iterator, &[arg(args, 0)]) {
        Ok(result) => result,
        Err(Abrupt::Throw(error)) => return rejected(agent, error),
        Err(other) => return Err(other),
    };
    let promise = resolved(agent, result)?;
    transform(agent, promise, Some(from_return_result), None, &[])
}

fn from_return_result(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if arg(args, 0).as_object().is_none() {
        return agent.type_error("the iterator return result is not an object");
    }
    Ok(Value::UNDEFINED)
}

// ---- async iteration ------------------------------------------------------------

struct Iteration {
    reader: Value,
    prevent_cancel: bool,
    ongoing: Value,
    finished: bool,
    end: Value,
}

impl Trace for Iteration {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.reader);
        visit(self.ongoing);
        visit(self.end);
    }
}

fn install_iteration(agent: &mut Agent) -> JsResult<()> {
    let async_iterator = agent.async_iterator_prototype()?;
    let prototype = agent.new_object_with(Some(async_iterator))?;
    for (name, behavior) in [
        ("next", iterator_next as NativeFn),
        ("return", iterator_return),
    ] {
        let key = agent.heap.key(name)?;
        let function =
            agent.new_native_function(behavior, name, if name == "next" { 0 } else { 1 })?;
        agent.define_property_or_throw(
            prototype,
            key,
            PropertyDescriptor::data_with(Value::object(function), true, true, true),
        )?;
    }
    let tag = agent.string("ReadableStream AsyncIterator")?;
    agent.define_property_or_throw(
        prototype,
        PropertyKey::Symbol(agent.symbols.to_string_tag),
        PropertyDescriptor::data_with(tag, false, false, true),
    )?;
    // The iterator prototype is reachable from the `values` closure.
    let values = agent.new_host_closure(values, "values", 0, &[Value::object(prototype)])?;
    let stream_prototype = super::prototype(agent, STREAM)?;
    let key = agent.heap.key("values")?;
    agent.define_property_or_throw(
        stream_prototype,
        key,
        PropertyDescriptor::data_with(Value::object(values), true, true, true),
    )?;
    agent.define_property_or_throw(
        stream_prototype,
        PropertyKey::Symbol(agent.symbols.async_iterator),
        PropertyDescriptor::data_with(Value::object(values), true, false, true),
    )
}

fn values(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    stream_of(agent, receiver)?;
    let prototype = agent
        .host_capture(0)
        .as_object()
        .expect("iterator prototype");
    let options = super::dictionary(agent, arg(args, 0), "the iterator options")?;
    let prevent_cancel = member(agent, options, "preventCancel")?;
    let prevent_cancel = agent.to_boolean(prevent_cancel);
    let reader = acquire_default_reader(agent, receiver)?;
    let end = agent.new_object_with(None)?;
    new_object(
        agent,
        ITERATOR,
        prototype,
        Iteration {
            reader,
            prevent_cancel,
            ongoing: Value::UNDEFINED,
            finished: false,
            end: Value::object(end),
        },
    )
}

fn iteration_state(agent: &Agent, value: Value) -> Option<Shared<Iteration>> {
    find(agent, value, ITERATOR)
}

fn iterator_next(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let Some(state) = iteration_state(agent, receiver) else {
        let error = type_error_value(agent, "expected a ReadableStream async iterator")?;
        return rejected(agent, error);
    };
    let ongoing = state.borrow().ongoing;
    let promise = if ongoing == Value::UNDEFINED {
        next_steps(agent, receiver, &[])?
    } else {
        transform(
            agent,
            ongoing,
            Some(next_steps_reaction),
            Some(next_steps_reaction),
            &[receiver],
        )?
    };
    state.borrow_mut().ongoing = promise;
    Ok(promise)
}

fn next_steps_reaction(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let iterator = agent.host_capture(0);
    next_steps(agent, iterator, &[])
}

fn next_steps(agent: &mut Agent, iterator: Value, _: &[Value]) -> JsResult<Value> {
    let state = iteration_state(agent, iterator).expect("iterator state");
    let (finished, reader, end) = {
        let state = state.borrow();
        (state.finished, state.reader, state.end)
    };
    if finished {
        let result = iter_result(agent, Value::UNDEFINED, true)?;
        return resolved(agent, result);
    }
    let promise = new_promise(agent)?;
    let request = super::new_object(
        agent,
        "ReadableStream iteration request",
        agent.intrinsics.object_prototype,
        IterationRequest {
            promise,
            reader,
            end,
        },
    )?;
    default_reader_read(
        agent,
        reader,
        Request::Steps(Steps {
            chunk: iteration_chunk,
            close: iteration_close,
            error: iteration_error,
            data: request,
        }),
    )?;
    transform(
        agent,
        promise,
        Some(iteration_fulfilled),
        Some(iteration_rejected),
        &[iterator],
    )
}

struct IterationRequest {
    promise: Value,
    reader: Value,
    end: Value,
}

impl Trace for IterationRequest {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.promise);
        visit(self.reader);
        visit(self.end);
    }
}

fn iteration_request(agent: &Agent, data: Value) -> (Value, Value, Value) {
    let state: Shared<IterationRequest> =
        find(agent, data, "ReadableStream iteration request").expect("iteration request");
    let state = state.borrow();
    (state.promise, state.reader, state.end)
}

fn iteration_chunk(agent: &mut Agent, data: Value, args: &[Value]) -> JsResult<Value> {
    let (promise, _, _) = iteration_request(agent, data);
    resolve(agent, promise, arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

fn iteration_close(agent: &mut Agent, data: Value, _: &[Value]) -> JsResult<Value> {
    let (promise, reader, end) = iteration_request(agent, data);
    default_reader_release(agent, reader)?;
    resolve(agent, promise, end)?;
    Ok(Value::UNDEFINED)
}

fn iteration_error(agent: &mut Agent, data: Value, args: &[Value]) -> JsResult<Value> {
    let (promise, reader, _) = iteration_request(agent, data);
    default_reader_release(agent, reader)?;
    reject(agent, promise, arg(args, 0));
    Ok(Value::UNDEFINED)
}

fn iteration_fulfilled(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let iterator = agent.host_capture(0);
    let state = iteration_state(agent, iterator).expect("iterator state");
    let next = arg(args, 0);
    let end = {
        let mut state = state.borrow_mut();
        state.ongoing = Value::UNDEFINED;
        state.end
    };
    if next == end {
        state.borrow_mut().finished = true;
        return iter_result(agent, Value::UNDEFINED, true);
    }
    iter_result(agent, next, false)
}

fn iteration_rejected(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let iterator = agent.host_capture(0);
    let state = iteration_state(agent, iterator).expect("iterator state");
    {
        let mut state = state.borrow_mut();
        state.ongoing = Value::UNDEFINED;
        state.finished = true;
    }
    Err(Abrupt::Throw(arg(args, 0)))
}

fn iterator_return(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let Some(state) = iteration_state(agent, receiver) else {
        let error = type_error_value(agent, "expected a ReadableStream async iterator")?;
        return rejected(agent, error);
    };
    let value = arg(args, 0);
    let ongoing = state.borrow().ongoing;
    let return_promise = if ongoing == Value::UNDEFINED {
        return_steps(agent, receiver, value)?
    } else {
        transform(
            agent,
            ongoing,
            Some(return_steps_reaction),
            Some(return_steps_reaction),
            &[receiver, value],
        )?
    };
    state.borrow_mut().ongoing = return_promise;
    transform(agent, return_promise, Some(return_done), None, &[value])
}

fn return_steps_reaction(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let iterator = agent.host_capture(0);
    let value = agent.host_capture(1);
    return_steps(agent, iterator, value)
}

fn return_steps(agent: &mut Agent, iterator: Value, value: Value) -> JsResult<Value> {
    let state = iteration_state(agent, iterator).expect("iterator state");
    let (finished, reader, prevent_cancel) = {
        let mut state = state.borrow_mut();
        let finished = state.finished;
        state.finished = true;
        (finished, state.reader, state.prevent_cancel)
    };
    if finished {
        return resolved(agent, Value::UNDEFINED);
    }
    let has_stream =
        reader_state(agent, reader).is_some_and(|r| r.borrow().stream != Value::UNDEFINED);
    if !has_stream {
        return resolved(agent, Value::UNDEFINED);
    }
    if !prevent_cancel {
        let stream = reader_state(agent, reader).map_or(Value::UNDEFINED, |r| r.borrow().stream);
        let result = cancel_stream(agent, stream, value)?;
        default_reader_release(agent, reader)?;
        return Ok(result);
    }
    default_reader_release(agent, reader)?;
    resolved(agent, Value::UNDEFINED)
}

fn return_done(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let value = agent.host_capture(0);
    iter_result(agent, value, true)
}

// ---- native sources -----------------------------------------------------------

/// A pull source an embedder supplies for a stream of `Uint8Array` chunks
/// (Fetch and Blob bodies).
pub(crate) trait ReadableSource {
    /// The next chunk, `None` at the end, or an error value.
    fn pull(&self, agent: &mut Agent) -> JsResult<Option<Vec<u8>>>;
}

struct NativeSource(std::rc::Rc<dyn ReadableSource>, std::cell::Cell<Value>);

impl Trace for NativeSource {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.1.get());
    }
}

/// A readable byte stream fed by a native source, with a high water mark
/// of zero so that nothing is read before script asks for it.
pub(crate) fn new_readable_from_source(
    agent: &mut Agent,
    source: std::rc::Rc<dyn ReadableSource>,
) -> JsResult<Value> {
    let data = super::new_object(
        agent,
        "ReadableStream native source",
        agent.intrinsics.object_prototype,
        NativeSource(source, std::cell::Cell::new(Value::UNDEFINED)),
    )?;
    super::rooted(agent, data, |agent| {
        let stream = byte::create_byte_stream(
            agent,
            Algorithm::Native {
                run: native_pull,
                data,
            },
            Algorithm::Noop,
        )?;
        let state: Shared<NativeSource> =
            find(agent, data, "ReadableStream native source").expect("native source");
        state.borrow().1.set(stream);
        Ok(stream)
    })
}

fn native_pull(agent: &mut Agent, data: Value, _: &[Value]) -> JsResult<Value> {
    let state: Shared<NativeSource> =
        find(agent, data, "ReadableStream native source").expect("native source");
    let (source, stream) = {
        let state = state.borrow();
        (std::rc::Rc::clone(&state.0), state.1.get())
    };
    let controller = controller_of(agent, stream);
    match source.pull(agent) {
        Ok(Some(bytes)) => {
            let owner = controller.as_object().expect("a byte controller");
            let chunk = agent.new_web_uint8_array(owner, &bytes)?;
            byte::controller_enqueue_steps(agent, controller, chunk)?;
        }
        Ok(None) => {
            byte::controller_close_steps(agent, controller)?;
            byte::respond_to_pending_after_close(agent, controller)?;
        }
        Err(Abrupt::Throw(error)) => byte::controller_error(agent, controller, error)?,
        Err(other) => return Err(other),
    }
    resolved(agent, Value::UNDEFINED)
}

// ---- embedder operations ------------------------------------------------------

/// Whether `value` is a `ReadableStream`.
pub(crate) fn is_readable_stream(agent: &Agent, value: Value) -> bool {
    stream_state(agent, value).is_some()
}

/// ReadableStreamTee with `cloneForBranch2` false.
pub(crate) fn tee_stream(agent: &mut Agent, stream: Value) -> JsResult<[Value; 2]> {
    let byte = stream_state(agent, stream).is_some_and(|state| state.borrow().byte);
    if byte {
        byte::tee(agent, stream)
    } else {
        default_tee(agent, stream, false)
    }
}

/// ReadableStreamTee with `cloneForBranch2` true (Fetch "clone a body", TD-244).
pub(crate) fn tee_stream_clone(agent: &mut Agent, stream: Value) -> JsResult<[Value; 2]> {
    let byte = stream_state(agent, stream).is_some_and(|state| state.borrow().byte);
    if byte {
        byte::tee(agent, stream)
    } else {
        default_tee(agent, stream, true)
    }
}

const READ_ALL: &str = "ReadableStream read all";

struct ReadAll {
    reader: Value,
    success: NativeFn,
    failure: NativeFn,
    data: Value,
    bytes: Vec<u8>,
    /// A read loop is on the stack; chunk steps set `again` instead of
    /// recursing, so a long queue of chunks does not grow the stack.
    looping: bool,
    again: bool,
}

impl Trace for ReadAll {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.reader);
        visit(self.data);
    }
}

/// Streams "read all bytes": lock the stream and read it to the end, then
/// call `success(agent, data, [Uint8Array])` with every chunk's bytes, or
/// `failure(agent, data, [error])` with the stream's error or a
/// `TypeError` for a chunk that is not a `Uint8Array`. No promise is
/// resolved with the bytes, so a patched `then` cannot intercept them.
pub(crate) fn read_all_bytes(
    agent: &mut Agent,
    stream: Value,
    success: NativeFn,
    failure: NativeFn,
    data: Value,
) -> JsResult<()> {
    let reader = acquire_default_reader(agent, stream)?;
    let state = super::new_object(
        agent,
        READ_ALL,
        agent.intrinsics.object_prototype,
        ReadAll {
            reader,
            success,
            failure,
            data,
            bytes: Vec::new(),
            looping: false,
            again: false,
        },
    )?;
    super::rooted(agent, state, |agent| read_all_loop(agent, state))
}

fn read_all_state(agent: &Agent, data: Value) -> Shared<ReadAll> {
    find(agent, data, READ_ALL).expect("read-all state")
}

fn read_all_loop(agent: &mut Agent, data: Value) -> JsResult<()> {
    let state = read_all_state(agent, data);
    state.borrow_mut().looping = true;
    loop {
        state.borrow_mut().again = false;
        let reader = state.borrow().reader;
        default_reader_read(
            agent,
            reader,
            Request::Steps(Steps {
                chunk: read_all_chunk,
                close: read_all_close,
                error: read_all_error,
                data,
            }),
        )?;
        if !state.borrow().again {
            break;
        }
    }
    state.borrow_mut().looping = false;
    Ok(())
}

fn read_all_chunk(agent: &mut Agent, data: Value, args: &[Value]) -> JsResult<Value> {
    let chunk = arg(args, 0);
    let view = agent
        .web_view(chunk)
        .filter(|view| matches!(view.kind, rustic_js::runtime::WebViewKind::Typed(1)));
    let state = read_all_state(agent, data);
    let Some(view) = view else {
        let (failure, target) = {
            let state = state.borrow();
            (state.failure, state.data)
        };
        let error = super::type_error_value(agent, "a body chunk must be a Uint8Array")?;
        // The loop stops here: no further read is issued.
        failure(agent, target, &[error])?;
        return Ok(Value::UNDEFINED);
    };
    {
        let source = agent.web_buffer_bytes(view.buffer);
        let start = view.byte_offset.min(source.len());
        let end = (view.byte_offset + view.byte_length).min(source.len());
        let mut state = state.borrow_mut();
        state
            .bytes
            .try_reserve(end - start)
            .map_err(|_| Abrupt::OutOfMemory)?;
        state.bytes.extend_from_slice(&source[start..end]);
    }
    if state.borrow().looping {
        state.borrow_mut().again = true;
    } else {
        read_all_loop(agent, data)?;
    }
    Ok(Value::UNDEFINED)
}

fn read_all_close(agent: &mut Agent, data: Value, _: &[Value]) -> JsResult<Value> {
    let state = read_all_state(agent, data);
    let (reader, success, target, bytes) = {
        let mut state = state.borrow_mut();
        (
            state.reader,
            state.success,
            state.data,
            std::mem::take(&mut state.bytes),
        )
    };
    let owner = reader.as_object().expect("a reader object");
    let array = agent.new_web_uint8_array(owner, &bytes)?;
    success(agent, target, &[array])?;
    Ok(Value::UNDEFINED)
}

fn read_all_error(agent: &mut Agent, data: Value, args: &[Value]) -> JsResult<Value> {
    let (failure, target) = {
        let state = read_all_state(agent, data);
        let state = state.borrow();
        (state.failure, state.data)
    };
    failure(agent, target, &[arg(args, 0)])?;
    Ok(Value::UNDEFINED)
}
