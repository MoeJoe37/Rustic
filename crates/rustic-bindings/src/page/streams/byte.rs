//! Readable byte streams (Streams §4.7–4.10): the byte stream controller,
//! BYOB readers and requests, pull-into descriptors and byte teeing.

use std::collections::VecDeque;

use rustic_js::runtime::{Abrupt, Agent, JsResult, ObjectId, Value, WebView, WebViewKind};

use super::readable::{
    self, Reader, Request, SourceDictionary, State, Steps, add_read_request, close_stream,
    error_stream, fulfill_read_request, has_default_reader, num_read_requests, reader_state,
    stream_state,
};
use super::{
    Algorithm, Trace, arg, find, method_algorithm, new_branded, new_object, new_promise, rejected,
    resolve, resolved, this, type_error_value, upon,
};

pub(super) const CONTROLLER: &str = "ReadableByteStreamController";
pub(super) const BYOB_READER: &str = "ReadableStreamBYOBReader";
const BYOB_REQUEST: &str = "ReadableStreamBYOBRequest";
const TEE: &str = "ReadableStream byte tee state";

const UINT8: WebViewKind = WebViewKind::Typed(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReaderType {
    Default,
    Byob,
    None,
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    buffer: ObjectId,
    byte_offset: usize,
    byte_length: usize,
}

#[derive(Clone, Copy, Debug)]
struct PullInto {
    buffer: ObjectId,
    buffer_byte_length: usize,
    byte_offset: usize,
    byte_length: usize,
    bytes_filled: usize,
    minimum_fill: usize,
    element_size: usize,
    kind: WebViewKind,
    reader_type: ReaderType,
}

pub(super) struct ByteController {
    stream: Value,
    byob_request: Value,
    pending: VecDeque<PullInto>,
    queue: VecDeque<Entry>,
    queue_total: usize,
    started: bool,
    close_requested: bool,
    pull_again: bool,
    pulling: bool,
    high_water_mark: f64,
    auto_allocate_chunk_size: Option<usize>,
    pull: Algorithm,
    cancel: Algorithm,
}

impl Trace for ByteController {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.stream);
        visit(self.byob_request);
        for entry in &self.pending {
            visit(Value::object(entry.buffer));
        }
        for entry in &self.queue {
            visit(Value::object(entry.buffer));
        }
        self.pull.trace(visit);
        self.cancel.trace(visit);
    }
}

struct ByobRequest {
    controller: Value,
    view: Value,
}

impl Trace for ByobRequest {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.controller);
        visit(self.view);
    }
}

type Shared<T> = std::rc::Rc<std::cell::RefCell<T>>;

fn controller_state(agent: &Agent, controller: Value) -> Option<Shared<ByteController>> {
    find(agent, controller, CONTROLLER)
}

fn require(agent: &Agent, controller: Value) -> Shared<ByteController> {
    controller_state(agent, controller).expect("a byte stream controller")
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    super::install_plain(
        agent,
        CONTROLLER,
        super::super::illegal_constructor,
        0,
        &[
            ("byobRequest", "get byobRequest", byob_request_getter),
            ("desiredSize", "get desiredSize", desired_size_getter),
        ],
        &[
            ("close", close_method, 0),
            ("enqueue", enqueue_method, 1),
            ("error", error_method, 0),
        ],
    )?;
    super::install_plain(
        agent,
        BYOB_READER,
        construct_reader,
        1,
        &[("closed", "get closed", readable::reader_closed)],
        &[
            ("read", reader_read, 1),
            ("releaseLock", reader_release_lock, 0),
            ("cancel", readable::reader_cancel, 0),
        ],
    )?;
    super::install_plain(
        agent,
        BYOB_REQUEST,
        super::super::illegal_constructor,
        0,
        &[("view", "get view", request_view)],
        &[
            ("respond", request_respond, 1),
            ("respondWithNewView", request_respond_with_new_view, 1),
        ],
    )
}

// ---- set-up -------------------------------------------------------------------

fn new_controller(agent: &mut Agent, stream: Value) -> JsResult<Value> {
    new_branded(
        agent,
        CONTROLLER,
        ByteController {
            stream,
            byob_request: Value::NULL,
            pending: VecDeque::new(),
            queue: VecDeque::new(),
            queue_total: 0,
            started: false,
            close_requested: false,
            pull_again: false,
            pulling: false,
            high_water_mark: 0.0,
            auto_allocate_chunk_size: None,
            pull: Algorithm::Noop,
            cancel: Algorithm::Noop,
        },
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "the Streams abstract operation's parameters"
)]
fn set_up(
    agent: &mut Agent,
    stream: Value,
    controller: Value,
    start: Algorithm,
    pull: Algorithm,
    cancel: Algorithm,
    high_water_mark: f64,
    auto_allocate_chunk_size: Option<usize>,
) -> JsResult<()> {
    {
        let state = require(agent, controller);
        let mut state = state.borrow_mut();
        state.high_water_mark = high_water_mark;
        state.auto_allocate_chunk_size = auto_allocate_chunk_size;
        state.pull = pull;
        state.cancel = cancel;
    }
    if let Some(state) = stream_state(agent, stream) {
        let mut state = state.borrow_mut();
        state.controller = controller;
        state.byte = true;
    }
    let start_result = readable::call_start(agent, start, controller)?;
    let start_promise = resolved(agent, start_result)?;
    upon(
        agent,
        start_promise,
        Some(started),
        Some(start_failed),
        &[controller],
    )
}

fn started(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let controller = agent.host_capture(0);
    require(agent, controller).borrow_mut().started = true;
    call_pull_if_needed(agent, controller)?;
    Ok(Value::UNDEFINED)
}

fn start_failed(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let controller = agent.host_capture(0);
    controller_error(agent, controller, arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

pub(super) fn set_up_from_source(
    agent: &mut Agent,
    stream: Value,
    source: Value,
    dictionary: &SourceDictionary,
    high_water_mark: f64,
) -> JsResult<()> {
    let auto = match dictionary.auto_allocate_chunk_size {
        Some(0) => return agent.type_error("autoAllocateChunkSize must be positive"),
        Some(size) => match usize::try_from(size) {
            Ok(size) => Some(size),
            Err(_) => return super::range_error(agent, "autoAllocateChunkSize is too large"),
        },
        None => None,
    };
    let controller = new_controller(agent, stream)?;
    set_up(
        agent,
        stream,
        controller,
        method_algorithm(source, dictionary.start),
        method_algorithm(source, dictionary.pull),
        method_algorithm(source, dictionary.cancel),
        high_water_mark,
        auto,
    )
}

/// `CreateReadableByteStream(start, pull, cancel)` with a native pull.
pub(super) fn create_byte_stream(
    agent: &mut Agent,
    pull: Algorithm,
    cancel: Algorithm,
) -> JsResult<Value> {
    let stream = readable::allocate_stream(agent, None)?;
    super::rooted(agent, stream, |agent| {
        let controller = new_controller(agent, stream)?;
        set_up(
            agent,
            stream,
            controller,
            Algorithm::Noop,
            pull,
            cancel,
            0.0,
            None,
        )?;
        Ok(stream)
    })
}

// ---- controller algorithms -----------------------------------------------------

fn stream_of(agent: &Agent, controller: Value) -> Value {
    controller_state(agent, controller).map_or(Value::UNDEFINED, |state| state.borrow().stream)
}

fn stream_status(agent: &Agent, stream: Value) -> State {
    stream_state(agent, stream).map_or(State::Closed, |state| state.borrow().state)
}

fn has_byob_reader(agent: &Agent, stream: Value) -> bool {
    let Some(stream) = stream_state(agent, stream) else {
        return false;
    };
    let reader = stream.borrow().reader;
    reader_state(agent, reader).is_some_and(|reader| reader.borrow().byob)
}

fn desired_size(agent: &Agent, controller: Value) -> Option<f64> {
    let state = controller_state(agent, controller)?;
    let state = state.borrow();
    match stream_status(agent, state.stream) {
        State::Errored => None,
        State::Closed => Some(0.0),
        State::Readable => Some(state.high_water_mark - state.queue_total as f64),
    }
}

fn should_call_pull(agent: &Agent, controller: Value) -> bool {
    let Some(state) = controller_state(agent, controller) else {
        return false;
    };
    let (stream, close_requested, started) = {
        let state = state.borrow();
        (state.stream, state.close_requested, state.started)
    };
    if stream_status(agent, stream) != State::Readable || close_requested || !started {
        return false;
    }
    if (has_default_reader(agent, stream) || has_byob_reader(agent, stream))
        && num_read_requests(agent, stream) > 0
    {
        return true;
    }
    desired_size(agent, controller).is_some_and(|size| size > 0.0)
}

pub(super) fn call_pull_if_needed(agent: &mut Agent, controller: Value) -> JsResult<()> {
    if !should_call_pull(agent, controller) {
        return Ok(());
    }
    let state = require(agent, controller);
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
        let state = require(agent, controller);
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
    controller_error(agent, controller, arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

fn clear_algorithms(state: &mut ByteController) {
    state.pull = Algorithm::Noop;
    state.cancel = Algorithm::Noop;
}

fn invalidate_byob_request(agent: &mut Agent, controller: Value) {
    let state = require(agent, controller);
    let request = std::mem::replace(&mut state.borrow_mut().byob_request, Value::NULL);
    if let Some(request) = find::<ByobRequest>(agent, request, BYOB_REQUEST) {
        let mut request = request.borrow_mut();
        request.controller = Value::UNDEFINED;
        request.view = Value::NULL;
    }
}

fn clear_pending_pull_intos(agent: &mut Agent, controller: Value) {
    invalidate_byob_request(agent, controller);
    require(agent, controller).borrow_mut().pending.clear();
}

/// `ReadableByteStreamControllerClose`.
pub(super) fn controller_close_steps(agent: &mut Agent, controller: Value) -> JsResult<()> {
    let state = require(agent, controller);
    let stream = state.borrow().stream;
    if state.borrow().close_requested || stream_status(agent, stream) != State::Readable {
        return Ok(());
    }
    if state.borrow().queue_total > 0 {
        state.borrow_mut().close_requested = true;
        return Ok(());
    }
    let misaligned = state
        .borrow()
        .pending
        .front()
        .is_some_and(|first| first.bytes_filled % first.element_size != 0);
    if misaligned {
        let error = type_error_value(agent, "the BYOB request was only partially filled")?;
        controller_error(agent, controller, error)?;
        return Err(Abrupt::Throw(error));
    }
    clear_algorithms(&mut state.borrow_mut());
    close_stream(agent, stream)
}

/// After a native source closes, answer a waiting BYOB read with an empty
/// view as a source calling `respond(0)` would.
pub(super) fn respond_to_pending_after_close(agent: &mut Agent, controller: Value) -> JsResult<()> {
    let pending = require(agent, controller).borrow().pending.is_empty();
    if !pending {
        respond(agent, controller, 0)?;
    }
    Ok(())
}

fn convert_pull_into(agent: &mut Agent, descriptor: &PullInto) -> JsResult<Value> {
    let buffer = agent.transfer_array_buffer(descriptor.buffer)?;
    let view = agent.new_web_view(
        descriptor.kind,
        buffer,
        descriptor.byte_offset,
        descriptor.bytes_filled / descriptor.element_size,
    )?;
    Ok(Value::object(view))
}

fn commit_pull_into(agent: &mut Agent, stream: Value, descriptor: PullInto) -> JsResult<()> {
    let done = stream_status(agent, stream) == State::Closed;
    let view = convert_pull_into(agent, &descriptor)?;
    if descriptor.reader_type == ReaderType::Default {
        fulfill_read_request(agent, stream, view, done)
    } else {
        fulfill_read_into_request(agent, stream, view, done)
    }
}

fn fulfill_read_into_request(
    agent: &mut Agent,
    stream: Value,
    chunk: Value,
    done: bool,
) -> JsResult<()> {
    let reader = stream_state(agent, stream).map_or(Value::UNDEFINED, |s| s.borrow().reader);
    let Some(reader) = reader_state(agent, reader) else {
        return Ok(());
    };
    let request = reader.borrow_mut().requests.pop_front();
    match request {
        Some(request) if done => request.close(agent, chunk),
        Some(request) => request.chunk(agent, chunk),
        None => Ok(()),
    }
}

/// `ReadableByteStreamControllerEnqueue`.
pub(super) fn controller_enqueue_steps(
    agent: &mut Agent,
    controller: Value,
    chunk: Value,
) -> JsResult<()> {
    let state = require(agent, controller);
    let stream = state.borrow().stream;
    if state.borrow().close_requested || stream_status(agent, stream) != State::Readable {
        return Ok(());
    }
    let Some(view) = agent.web_view(chunk) else {
        return agent.type_error("expected an ArrayBufferView");
    };
    if agent.is_detached_buffer(view.buffer) {
        return agent.type_error("the chunk's buffer is detached");
    }
    let transferred = agent.transfer_array_buffer(view.buffer)?;
    let first = state.borrow().pending.front().copied();
    if let Some(first) = first {
        if agent.is_detached_buffer(first.buffer) {
            return agent.type_error("the pending BYOB buffer is detached");
        }
        invalidate_byob_request(agent, controller);
        let buffer = agent.transfer_array_buffer(first.buffer)?;
        if let Some(front) = state.borrow_mut().pending.front_mut() {
            front.buffer = buffer;
        }
        if first.reader_type == ReaderType::None {
            let first = state.borrow().pending.front().copied().expect("pending");
            enqueue_detached_pull_into(agent, controller, first)?;
        }
    }
    if has_default_reader(agent, stream) {
        process_read_requests_using_queue(agent, controller)?;
        if num_read_requests(agent, stream) == 0 {
            enqueue_chunk(
                agent,
                controller,
                transferred,
                view.byte_offset,
                view.byte_length,
            )?;
        } else {
            if !state.borrow().pending.is_empty() {
                shift_pending(agent, controller);
            }
            let chunk =
                agent.new_web_view(UINT8, transferred, view.byte_offset, view.byte_length)?;
            fulfill_read_request(agent, stream, Value::object(chunk), false)?;
        }
    } else if has_byob_reader(agent, stream) {
        enqueue_chunk(
            agent,
            controller,
            transferred,
            view.byte_offset,
            view.byte_length,
        )?;
        let filled = process_pull_intos_using_queue(agent, controller)?;
        for descriptor in filled {
            commit_pull_into(agent, stream, descriptor)?;
        }
    } else {
        enqueue_chunk(
            agent,
            controller,
            transferred,
            view.byte_offset,
            view.byte_length,
        )?;
    }
    call_pull_if_needed(agent, controller)
}

fn enqueue_chunk(
    agent: &mut Agent,
    controller: Value,
    buffer: ObjectId,
    byte_offset: usize,
    byte_length: usize,
) -> JsResult<()> {
    let state = require(agent, controller);
    let mut state = state.borrow_mut();
    state
        .queue
        .try_reserve(1)
        .map_err(|_| Abrupt::OutOfMemory)?;
    state.queue.push_back(Entry {
        buffer,
        byte_offset,
        byte_length,
    });
    state.queue_total += byte_length;
    Ok(())
}

fn clone_buffer(
    agent: &mut Agent,
    buffer: ObjectId,
    byte_offset: usize,
    byte_length: usize,
) -> JsResult<ObjectId> {
    let clone = agent.new_array_buffer(byte_length)?;
    agent.copy_web_buffer_bytes(clone, 0, buffer, byte_offset, byte_length)?;
    Ok(clone)
}

fn enqueue_cloned_chunk(
    agent: &mut Agent,
    controller: Value,
    buffer: ObjectId,
    byte_offset: usize,
    byte_length: usize,
) -> JsResult<()> {
    let clone = match clone_buffer(agent, buffer, byte_offset, byte_length) {
        Ok(clone) => clone,
        Err(Abrupt::Throw(error)) => {
            controller_error(agent, controller, error)?;
            return Err(Abrupt::Throw(error));
        }
        Err(other) => return Err(other),
    };
    enqueue_chunk(agent, controller, clone, 0, byte_length)
}

fn enqueue_detached_pull_into(
    agent: &mut Agent,
    controller: Value,
    descriptor: PullInto,
) -> JsResult<()> {
    if descriptor.bytes_filled > 0 {
        enqueue_cloned_chunk(
            agent,
            controller,
            descriptor.buffer,
            descriptor.byte_offset,
            descriptor.bytes_filled,
        )?;
    }
    shift_pending(agent, controller);
    Ok(())
}

/// `ReadableByteStreamControllerError`.
pub(super) fn controller_error(agent: &mut Agent, controller: Value, error: Value) -> JsResult<()> {
    let Some(state) = controller_state(agent, controller) else {
        return Ok(());
    };
    let stream = state.borrow().stream;
    if stream_status(agent, stream) != State::Readable {
        return Ok(());
    }
    clear_pending_pull_intos(agent, controller);
    {
        let mut state = state.borrow_mut();
        state.queue.clear();
        state.queue_total = 0;
        clear_algorithms(&mut state);
    }
    error_stream(agent, stream, error)
}

fn fill_head(agent: &Agent, controller: Value, size: usize) {
    if let Some(front) = require(agent, controller).borrow_mut().pending.front_mut() {
        front.bytes_filled += size;
    }
}

/// `ReadableByteStreamControllerFillPullIntoDescriptorFromQueue` for the
/// head descriptor (the only one the algorithm fills in place).
fn fill_head_from_queue(agent: &mut Agent, controller: Value) -> JsResult<bool> {
    let state = require(agent, controller);
    let descriptor = *state.borrow().pending.front().expect("a pending pull-into");
    let queue_total = state.borrow().queue_total;
    let max_to_copy = queue_total.min(descriptor.byte_length - descriptor.bytes_filled);
    let max_filled = descriptor.bytes_filled + max_to_copy;
    let mut remaining = max_to_copy;
    let mut ready = false;
    let aligned = max_filled - max_filled % descriptor.element_size;
    if aligned >= descriptor.minimum_fill {
        remaining = aligned - descriptor.bytes_filled;
        ready = true;
    }
    while remaining > 0 {
        agent.check_native_work()?;
        let head = *state.borrow().queue.front().expect("queued bytes");
        let to_copy = remaining.min(head.byte_length);
        let filled = state.borrow().pending.front().map_or(0, |d| d.bytes_filled);
        let target = state
            .borrow()
            .pending
            .front()
            .map_or(descriptor.buffer, |d| d.buffer);
        agent.copy_web_buffer_bytes(
            target,
            descriptor.byte_offset + filled,
            head.buffer,
            head.byte_offset,
            to_copy,
        )?;
        {
            let mut state = state.borrow_mut();
            if head.byte_length == to_copy {
                state.queue.pop_front();
            } else if let Some(front) = state.queue.front_mut() {
                front.byte_offset += to_copy;
                front.byte_length -= to_copy;
            }
            state.queue_total -= to_copy;
        }
        fill_head(agent, controller, to_copy);
        remaining -= to_copy;
    }
    Ok(ready)
}

/// Fill a descriptor that is not yet pending (`PullInto` before queueing).
fn fill_from_queue_detached(
    agent: &mut Agent,
    controller: Value,
    descriptor: &mut PullInto,
) -> JsResult<bool> {
    let state = require(agent, controller);
    state.borrow_mut().pending.push_front(*descriptor);
    let ready = fill_head_from_queue(agent, controller);
    let filled = state
        .borrow_mut()
        .pending
        .pop_front()
        .expect("pushed above");
    *descriptor = filled;
    ready
}

fn fill_read_request_from_queue(
    agent: &mut Agent,
    controller: Value,
    request: Request,
) -> JsResult<()> {
    let state = require(agent, controller);
    let entry = {
        let mut state = state.borrow_mut();
        let entry = state.queue.pop_front().expect("queued bytes");
        state.queue_total -= entry.byte_length;
        entry
    };
    handle_queue_drain(agent, controller)?;
    let view = agent.new_web_view(UINT8, entry.buffer, entry.byte_offset, entry.byte_length)?;
    request.chunk(agent, Value::object(view))
}

/// `ReadableByteStreamControllerGetBYOBRequest`.
fn get_byob_request(agent: &mut Agent, controller: Value) -> JsResult<Value> {
    let state = require(agent, controller);
    let (current, first) = {
        let state = state.borrow();
        (state.byob_request, state.pending.front().copied())
    };
    if current != Value::NULL {
        return Ok(current);
    }
    let Some(first) = first else {
        return Ok(Value::NULL);
    };
    let view = agent.new_web_view(
        UINT8,
        first.buffer,
        first.byte_offset + first.bytes_filled,
        first.byte_length - first.bytes_filled,
    )?;
    let request = new_branded(
        agent,
        BYOB_REQUEST,
        ByobRequest {
            controller,
            view: Value::object(view),
        },
    )?;
    state.borrow_mut().byob_request = request;
    Ok(request)
}

fn handle_queue_drain(agent: &mut Agent, controller: Value) -> JsResult<()> {
    let state = require(agent, controller);
    let (empty, close_requested, stream) = {
        let state = state.borrow();
        (state.queue_total == 0, state.close_requested, state.stream)
    };
    if empty && close_requested {
        clear_algorithms(&mut state.borrow_mut());
        close_stream(agent, stream)
    } else {
        call_pull_if_needed(agent, controller)
    }
}

fn process_pull_intos_using_queue(agent: &mut Agent, controller: Value) -> JsResult<Vec<PullInto>> {
    let state = require(agent, controller);
    let mut filled = Vec::new();
    loop {
        agent.check_native_work()?;
        let (pending, empty) = {
            let state = state.borrow();
            (state.pending.is_empty(), state.queue_total == 0)
        };
        if pending || empty {
            break;
        }
        if fill_head_from_queue(agent, controller)? {
            filled.push(shift_pending(agent, controller).expect("pending"));
        }
    }
    Ok(filled)
}

fn process_read_requests_using_queue(agent: &mut Agent, controller: Value) -> JsResult<()> {
    let stream = stream_of(agent, controller);
    let reader = stream_state(agent, stream).map_or(Value::UNDEFINED, |s| s.borrow().reader);
    let Some(reader) = reader_state(agent, reader) else {
        return Ok(());
    };
    loop {
        agent.check_native_work()?;
        if reader.borrow().requests.is_empty() {
            return Ok(());
        }
        if require(agent, controller).borrow().queue_total == 0 {
            return Ok(());
        }
        let request = reader.borrow_mut().requests.pop_front().expect("a request");
        fill_read_request_from_queue(agent, controller, request)?;
    }
}

/// `ReadableByteStreamControllerPullInto(controller, view, min, request)`.
fn pull_into(
    agent: &mut Agent,
    controller: Value,
    view: WebView,
    min: usize,
    request: Request,
) -> JsResult<()> {
    let stream = stream_of(agent, controller);
    let element_size = view.element_size;
    let minimum_fill = min * element_size;
    let buffer = match agent.transfer_array_buffer(view.buffer) {
        Ok(buffer) => buffer,
        Err(Abrupt::Throw(error)) => return request.error(agent, error),
        Err(other) => return Err(other),
    };
    let mut descriptor = PullInto {
        buffer,
        buffer_byte_length: agent.web_buffer_length(buffer),
        byte_offset: view.byte_offset,
        byte_length: view.byte_length,
        bytes_filled: 0,
        minimum_fill,
        element_size,
        kind: view.kind,
        reader_type: ReaderType::Byob,
    };
    let state = require(agent, controller);
    if !state.borrow().pending.is_empty() {
        state.borrow_mut().pending.push_back(descriptor);
        return add_read_request(agent, stream, request);
    }
    if stream_status(agent, stream) == State::Closed {
        let empty = agent.new_web_view(
            descriptor.kind,
            descriptor.buffer,
            descriptor.byte_offset,
            0,
        )?;
        return request.close(agent, Value::object(empty));
    }
    if state.borrow().queue_total > 0 {
        if fill_from_queue_detached(agent, controller, &mut descriptor)? {
            let filled = convert_pull_into(agent, &descriptor)?;
            handle_queue_drain(agent, controller)?;
            return request.chunk(agent, filled);
        }
        if state.borrow().close_requested {
            let error = type_error_value(agent, "the stream is closing")?;
            controller_error(agent, controller, error)?;
            return request.error(agent, error);
        }
    }
    state.borrow_mut().pending.push_back(descriptor);
    add_read_request(agent, stream, request)?;
    call_pull_if_needed(agent, controller)
}

/// `ReadableByteStreamControllerRespond`.
fn respond(agent: &mut Agent, controller: Value, bytes_written: usize) -> JsResult<()> {
    let state = require(agent, controller);
    let Some(first) = state.borrow().pending.front().copied() else {
        return agent.type_error("there is no pending BYOB request");
    };
    let stream = state.borrow().stream;
    if stream_status(agent, stream) == State::Closed {
        if bytes_written != 0 {
            return agent.type_error("a closed stream can only respond with zero bytes");
        }
    } else {
        if bytes_written == 0 {
            return agent.type_error("a readable stream must respond with bytes");
        }
        if first.bytes_filled + bytes_written > first.byte_length {
            return super::range_error(agent, "bytesWritten is out of range");
        }
    }
    let buffer = agent.transfer_array_buffer(first.buffer)?;
    if let Some(front) = state.borrow_mut().pending.front_mut() {
        front.buffer = buffer;
    }
    respond_internal(agent, controller, bytes_written)
}

fn respond_in_closed_state(agent: &mut Agent, controller: Value, first: PullInto) -> JsResult<()> {
    if first.reader_type == ReaderType::None {
        shift_pending(agent, controller);
    }
    let stream = stream_of(agent, controller);
    if has_byob_reader(agent, stream) {
        let mut filled = Vec::new();
        while filled.len() < num_read_requests(agent, stream) {
            agent.check_native_work()?;
            match shift_pending(agent, controller) {
                Some(descriptor) => filled.push(descriptor),
                None => break,
            }
        }
        for descriptor in filled {
            commit_pull_into(agent, stream, descriptor)?;
        }
    }
    Ok(())
}

fn respond_in_readable_state(
    agent: &mut Agent,
    controller: Value,
    bytes_written: usize,
) -> JsResult<()> {
    fill_head(agent, controller, bytes_written);
    let state = require(agent, controller);
    let stream = state.borrow().stream;
    let descriptor = state.borrow().pending.front().copied().expect("pending");
    if descriptor.reader_type == ReaderType::None {
        enqueue_detached_pull_into(agent, controller, descriptor)?;
        let filled = process_pull_intos_using_queue(agent, controller)?;
        for descriptor in filled {
            commit_pull_into(agent, stream, descriptor)?;
        }
        return Ok(());
    }
    if descriptor.bytes_filled < descriptor.minimum_fill {
        return Ok(());
    }
    let mut descriptor = shift_pending(agent, controller).expect("pending");
    let remainder = descriptor.bytes_filled % descriptor.element_size;
    if remainder > 0 {
        let end = descriptor.byte_offset + descriptor.bytes_filled;
        enqueue_cloned_chunk(
            agent,
            controller,
            descriptor.buffer,
            end - remainder,
            remainder,
        )?;
    }
    descriptor.bytes_filled -= remainder;
    let filled = process_pull_intos_using_queue(agent, controller)?;
    commit_pull_into(agent, stream, descriptor)?;
    for descriptor in filled {
        commit_pull_into(agent, stream, descriptor)?;
    }
    Ok(())
}

fn respond_internal(agent: &mut Agent, controller: Value, bytes_written: usize) -> JsResult<()> {
    let state = require(agent, controller);
    let first = state.borrow().pending.front().copied().expect("pending");
    invalidate_byob_request(agent, controller);
    let stream = state.borrow().stream;
    if stream_status(agent, stream) == State::Closed {
        respond_in_closed_state(agent, controller, first)?;
    } else {
        respond_in_readable_state(agent, controller, bytes_written)?;
    }
    call_pull_if_needed(agent, controller)
}

/// `ReadableByteStreamControllerRespondWithNewView`.
fn respond_with_new_view(agent: &mut Agent, controller: Value, view: WebView) -> JsResult<()> {
    let state = require(agent, controller);
    let Some(first) = state.borrow().pending.front().copied() else {
        return agent.type_error("there is no pending BYOB request");
    };
    let stream = state.borrow().stream;
    if stream_status(agent, stream) == State::Closed {
        if view.byte_length != 0 {
            return agent.type_error("a closed stream can only respond with an empty view");
        }
    } else if view.byte_length == 0 {
        return agent.type_error("a readable stream must respond with bytes");
    }
    if first.byte_offset + first.bytes_filled != view.byte_offset {
        return super::range_error(agent, "the view's offset does not match the request");
    }
    if first.buffer_byte_length != agent.web_buffer_length(view.buffer) {
        return super::range_error(agent, "the view's buffer length does not match the request");
    }
    if first.bytes_filled + view.byte_length > first.byte_length {
        return super::range_error(agent, "the view is longer than the request");
    }
    let buffer = agent.transfer_array_buffer(view.buffer)?;
    if let Some(front) = state.borrow_mut().pending.front_mut() {
        front.buffer = buffer;
    }
    respond_internal(agent, controller, view.byte_length)
}

fn shift_pending(agent: &Agent, controller: Value) -> Option<PullInto> {
    require(agent, controller).borrow_mut().pending.pop_front()
}

/// `[[CancelSteps]]`.
pub(super) fn cancel_steps(agent: &mut Agent, controller: Value, reason: Value) -> JsResult<Value> {
    clear_pending_pull_intos(agent, controller);
    let state = require(agent, controller);
    let cancel = {
        let mut state = state.borrow_mut();
        state.queue.clear();
        state.queue_total = 0;
        state.cancel
    };
    let result = cancel.call(agent, &[reason])?;
    clear_algorithms(&mut state.borrow_mut());
    Ok(Value::object(result))
}

/// `[[PullSteps]]`.
pub(super) fn pull_steps(agent: &mut Agent, controller: Value, request: Request) -> JsResult<()> {
    let state = require(agent, controller);
    let stream = state.borrow().stream;
    if state.borrow().queue_total > 0 {
        return fill_read_request_from_queue(agent, controller, request);
    }
    let auto = state.borrow().auto_allocate_chunk_size;
    if let Some(size) = auto {
        let buffer = match agent.new_array_buffer(size) {
            Ok(buffer) => buffer,
            Err(Abrupt::Throw(error)) => return request.error(agent, error),
            Err(other) => return Err(other),
        };
        state.borrow_mut().pending.push_back(PullInto {
            buffer,
            buffer_byte_length: size,
            byte_offset: 0,
            byte_length: size,
            bytes_filled: 0,
            minimum_fill: 1,
            element_size: 1,
            kind: UINT8,
            reader_type: ReaderType::Default,
        });
    }
    add_read_request(agent, stream, request)?;
    call_pull_if_needed(agent, controller)
}

/// `[[ReleaseSteps]]`.
pub(super) fn release_steps(agent: &mut Agent, controller: Value) -> JsResult<()> {
    let Some(state) = controller_state(agent, controller) else {
        return Ok(());
    };
    let mut state = state.borrow_mut();
    if let Some(mut first) = state.pending.front().copied() {
        first.reader_type = ReaderType::None;
        state.pending.clear();
        state.pending.push_back(first);
    }
    Ok(())
}

// ---- controller interface -------------------------------------------------------

fn byob_request_getter(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    this::<ByteController>(agent, receiver, CONTROLLER)?;
    get_byob_request(agent, receiver)
}

fn desired_size_getter(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    this::<ByteController>(agent, receiver, CONTROLLER)?;
    Ok(desired_size(agent, receiver).map_or(Value::NULL, Value::number))
}

fn close_method(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let state = this::<ByteController>(agent, receiver, CONTROLLER)?;
    let (close_requested, stream) = {
        let state = state.borrow();
        (state.close_requested, state.stream)
    };
    if close_requested {
        return agent.type_error("the stream is already closing");
    }
    if stream_status(agent, stream) != State::Readable {
        return agent.type_error("the stream is not readable");
    }
    controller_close_steps(agent, receiver)?;
    Ok(Value::UNDEFINED)
}

fn enqueue_method(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let state = this::<ByteController>(agent, receiver, CONTROLLER)?;
    let chunk = arg(args, 0);
    let Some(view) = agent.web_view(chunk) else {
        return agent.type_error("expected an ArrayBufferView");
    };
    if view.byte_length == 0 {
        return agent.type_error("the chunk must not be empty");
    }
    if agent.web_buffer_length(view.buffer) == 0 {
        return agent.type_error("the chunk's buffer must not be empty");
    }
    let (close_requested, stream) = {
        let state = state.borrow();
        (state.close_requested, state.stream)
    };
    if close_requested {
        return agent.type_error("the stream is closing");
    }
    if stream_status(agent, stream) != State::Readable {
        return agent.type_error("the stream is not readable");
    }
    controller_enqueue_steps(agent, receiver, chunk)?;
    Ok(Value::UNDEFINED)
}

fn error_method(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    this::<ByteController>(agent, receiver, CONTROLLER)?;
    controller_error(agent, receiver, arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

// ---- BYOB request -------------------------------------------------------------------

fn request_view(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    Ok(this::<ByobRequest>(agent, receiver, BYOB_REQUEST)?
        .borrow()
        .view)
}

fn request_respond(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let state = this::<ByobRequest>(agent, receiver, BYOB_REQUEST)?;
    let bytes = crate::webidl::to_unsigned_long_long_enforce(agent, arg(args, 0))?;
    let (controller, view) = {
        let state = state.borrow();
        (state.controller, state.view)
    };
    if controller == Value::UNDEFINED {
        return agent.type_error("the BYOB request was invalidated");
    }
    let detached = agent
        .web_view(view)
        .is_none_or(|view| agent.is_detached_buffer(view.buffer));
    if detached {
        return agent.type_error("the BYOB request's buffer is detached");
    }
    let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
    respond(agent, controller, bytes)?;
    Ok(Value::UNDEFINED)
}

fn request_respond_with_new_view(
    agent: &mut Agent,
    receiver: Value,
    args: &[Value],
) -> JsResult<Value> {
    let state = this::<ByobRequest>(agent, receiver, BYOB_REQUEST)?;
    let Some(view) = agent.web_view(arg(args, 0)) else {
        return agent.type_error("expected an ArrayBufferView");
    };
    let controller = state.borrow().controller;
    if controller == Value::UNDEFINED {
        return agent.type_error("the BYOB request was invalidated");
    }
    if agent.is_detached_buffer(view.buffer) {
        return agent.type_error("the view's buffer is detached");
    }
    respond_with_new_view(agent, controller, view)?;
    Ok(Value::UNDEFINED)
}

// ---- BYOB reader --------------------------------------------------------------------

fn new_reader_state() -> Reader {
    Reader {
        stream: Value::UNDEFINED,
        closed: Value::UNDEFINED,
        byob: true,
        requests: VecDeque::new(),
    }
}

fn set_up_reader(agent: &mut Agent, reader: Value, stream: Value) -> JsResult<()> {
    if readable::is_locked(agent, stream) {
        return agent.type_error("the stream is already locked to a reader");
    }
    let byte = stream_state(agent, stream).is_some_and(|state| state.borrow().byte);
    if !byte {
        return agent.type_error("a BYOB reader needs a readable byte stream");
    }
    readable::reader_initialize(agent, reader, stream)
}

/// `AcquireReadableStreamBYOBReader(stream)`.
pub(super) fn acquire_byob_reader(agent: &mut Agent, stream: Value) -> JsResult<Value> {
    let reader = new_branded(agent, BYOB_READER, new_reader_state())?;
    set_up_reader(agent, reader, stream)?;
    Ok(reader)
}

fn construct_reader(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(target) = agent.new_target() else {
        return agent.type_error("ReadableStreamBYOBReader requires construction");
    };
    let stream = arg(args, 0);
    if stream_state(agent, stream).is_none() {
        return agent.type_error("expected a ReadableStream");
    }
    let prototype = agent.host_prototype_from_new_target(BYOB_READER, target)?;
    let reader = new_object(agent, BYOB_READER, prototype, new_reader_state())?;
    set_up_reader(agent, reader, stream)?;
    Ok(reader)
}

fn rejected_type_error(agent: &mut Agent, message: &str) -> JsResult<Value> {
    let error = type_error_value(agent, message)?;
    rejected(agent, error)
}

fn reader_read(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let Some(state) = find::<Reader>(agent, receiver, BYOB_READER) else {
        return rejected_type_error(agent, "expected a ReadableStreamBYOBReader");
    };
    let Some(view) = agent.web_view(arg(args, 0)) else {
        return rejected_type_error(agent, "expected an ArrayBufferView");
    };
    let options = match super::dictionary(agent, arg(args, 1), "the read options") {
        Ok(options) => options,
        Err(Abrupt::Throw(error)) => return rejected(agent, error),
        Err(other) => return Err(other),
    };
    let min = match super::member(agent, options, "min").and_then(|min| {
        if min == Value::UNDEFINED {
            Ok(1)
        } else {
            crate::webidl::to_unsigned_long_long_enforce(agent, min)
        }
    }) {
        Ok(min) => min,
        Err(Abrupt::Throw(error)) => return rejected(agent, error),
        Err(other) => return Err(other),
    };
    if view.byte_length == 0 {
        return rejected_type_error(agent, "the view must not be empty");
    }
    if agent.web_buffer_length(view.buffer) == 0 {
        return rejected_type_error(agent, "the view's buffer must not be empty");
    }
    if agent.is_detached_buffer(view.buffer) {
        return rejected_type_error(agent, "the view's buffer is detached");
    }
    if min == 0 {
        return rejected_type_error(agent, "min must be positive");
    }
    let limit = match view.kind {
        WebViewKind::DataView => view.byte_length,
        WebViewKind::Typed(_) => view.element_length(),
    };
    if min > limit as u64 {
        let error = agent.new_error(
            rustic_js::runtime::ErrorKind::RangeError,
            "min is larger than the view",
        )?;
        return rejected(agent, error);
    }
    let stream = state.borrow().stream;
    if stream == Value::UNDEFINED {
        return rejected_type_error(agent, "the reader has no stream");
    }
    let promise = new_promise(agent)?;
    byob_reader_read(
        agent,
        receiver,
        view,
        min as usize,
        Request::Promise(promise),
    )?;
    Ok(promise)
}

/// `ReadableStreamBYOBReaderRead(reader, view, min, readIntoRequest)`.
fn byob_reader_read(
    agent: &mut Agent,
    reader: Value,
    view: WebView,
    min: usize,
    request: Request,
) -> JsResult<()> {
    let stream = reader_state(agent, reader).map_or(Value::UNDEFINED, |r| r.borrow().stream);
    let Some(state) = stream_state(agent, stream) else {
        return agent.type_error("the reader has no stream");
    };
    let (current, stored_error, controller) = {
        let mut state = state.borrow_mut();
        state.disturbed = true;
        (state.state, state.stored_error, state.controller)
    };
    if current == State::Errored {
        return request.error(agent, stored_error);
    }
    pull_into(agent, controller, view, min, request)
}

fn byob_reader_release(agent: &mut Agent, reader: Value) -> JsResult<()> {
    readable::reader_release(agent, reader)?;
    let error = type_error_value(agent, "the reader's lock was released")?;
    let Some(state) = reader_state(agent, reader) else {
        return Ok(());
    };
    let requests = std::mem::take(&mut state.borrow_mut().requests);
    for request in requests {
        request.error(agent, error)?;
    }
    Ok(())
}

fn reader_release_lock(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let state = this::<Reader>(agent, receiver, BYOB_READER)?;
    if state.borrow().stream == Value::UNDEFINED {
        return Ok(Value::UNDEFINED);
    }
    byob_reader_release(agent, receiver)?;
    Ok(Value::UNDEFINED)
}

// ---- byte tee ---------------------------------------------------------------------

struct Tee {
    stream: Value,
    reader: Value,
    reading: bool,
    read_again: [bool; 2],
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

fn tee_state(agent: &Agent, value: Value) -> Shared<Tee> {
    find(agent, value, TEE).expect("byte tee state")
}

/// `ReadableByteStreamTee(stream)`.
pub(super) fn tee(agent: &mut Agent, stream: Value) -> JsResult<[Value; 2]> {
    let reader = readable::acquire_default_reader(agent, stream)?;
    let cancel_promise = new_promise(agent)?;
    let state = new_object(
        agent,
        TEE,
        agent.intrinsics.object_prototype,
        Tee {
            stream,
            reader,
            reading: false,
            read_again: [false, false],
            canceled: [false, false],
            reasons: [Value::UNDEFINED, Value::UNDEFINED],
            branches: [Value::UNDEFINED, Value::UNDEFINED],
            cancel_promise,
        },
    )?;
    super::rooted(agent, state, |agent| {
        let first = create_byte_stream(
            agent,
            Algorithm::Native {
                run: tee_pull::<0>,
                data: state,
            },
            Algorithm::Native {
                run: tee_cancel::<0>,
                data: state,
            },
        )?;
        tee_state(agent, state).borrow_mut().branches[0] = first;
        let second = create_byte_stream(
            agent,
            Algorithm::Native {
                run: tee_pull::<1>,
                data: state,
            },
            Algorithm::Native {
                run: tee_cancel::<1>,
                data: state,
            },
        )?;
        tee_state(agent, state).borrow_mut().branches[1] = second;
        forward_reader_error(agent, state, reader)?;
        Ok([first, second])
    })
}

fn forward_reader_error(agent: &mut Agent, tee: Value, reader: Value) -> JsResult<()> {
    let closed = reader_state(agent, reader).map_or(Value::UNDEFINED, |r| r.borrow().closed);
    upon(
        agent,
        closed,
        None,
        Some(tee_reader_errored),
        &[tee, reader],
    )
}

fn tee_reader_errored(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let tee = agent.host_capture(0);
    let reader = agent.host_capture(1);
    let state = tee_state(agent, tee);
    let (current, branches, canceled, cancel_promise) = {
        let state = state.borrow();
        (
            state.reader,
            state.branches,
            state.canceled,
            state.cancel_promise,
        )
    };
    if current != reader {
        return Ok(Value::UNDEFINED);
    }
    let reason = arg(args, 0);
    for branch in branches {
        let controller = readable::controller_of(agent, branch);
        controller_error(agent, controller, reason)?;
    }
    if !canceled[0] || !canceled[1] {
        resolve(agent, cancel_promise, Value::UNDEFINED)?;
    }
    Ok(Value::UNDEFINED)
}

fn clone_as_uint8_array(agent: &mut Agent, chunk: Value) -> JsResult<Value> {
    let Some(view) = agent.web_view(chunk) else {
        return agent.type_error("expected an ArrayBufferView");
    };
    let buffer = clone_buffer(agent, view.buffer, view.byte_offset, view.byte_length)?;
    agent
        .new_web_view(UINT8, buffer, 0, view.byte_length)
        .map(Value::object)
}

fn tee_pull<const BRANCH: usize>(agent: &mut Agent, data: Value, _: &[Value]) -> JsResult<Value> {
    let state = tee_state(agent, data);
    let branch = {
        let mut state = state.borrow_mut();
        if state.reading {
            state.read_again[BRANCH] = true;
            drop(state);
            return resolved(agent, Value::UNDEFINED);
        }
        state.reading = true;
        state.branches[BRANCH]
    };
    let controller = readable::controller_of(agent, branch);
    let request = get_byob_request(agent, controller)?;
    if request == Value::NULL {
        pull_with_default_reader(agent, data)?;
    } else {
        let view = find::<ByobRequest>(agent, request, BYOB_REQUEST)
            .map_or(Value::NULL, |r| r.borrow().view);
        pull_with_byob_reader(agent, data, view, BRANCH == 1)?;
    }
    resolved(agent, Value::UNDEFINED)
}

fn pull_with_default_reader(agent: &mut Agent, tee: Value) -> JsResult<()> {
    let state = tee_state(agent, tee);
    let (reader, stream) = {
        let state = state.borrow();
        (state.reader, state.stream)
    };
    let reader = if reader_state(agent, reader).is_some_and(|r| r.borrow().byob) {
        byob_reader_release(agent, reader)?;
        let reader = readable::acquire_default_reader(agent, stream)?;
        state.borrow_mut().reader = reader;
        forward_reader_error(agent, tee, reader)?;
        reader
    } else {
        reader
    };
    readable::default_reader_read(
        agent,
        reader,
        Request::Steps(Steps {
            chunk: default_tee_chunk,
            close: default_tee_close,
            error: tee_read_error,
            data: tee,
        }),
    )
}

fn default_tee_chunk(agent: &mut Agent, data: Value, args: &[Value]) -> JsResult<Value> {
    let callback = agent.new_host_closure(default_tee_chunk_task, "", 1, &[data])?;
    agent.enqueue_microtask(Value::object(callback), arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

fn default_tee_chunk_task(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let tee = agent.host_capture(0);
    let chunk = arg(args, 0);
    let state = tee_state(agent, tee);
    let (canceled, branches, stream, cancel_promise) = {
        let mut state = state.borrow_mut();
        state.read_again = [false, false];
        (
            state.canceled,
            state.branches,
            state.stream,
            state.cancel_promise,
        )
    };
    let mut second = chunk;
    if !canceled[0] && !canceled[1] {
        match clone_as_uint8_array(agent, chunk) {
            Ok(clone) => second = clone,
            Err(Abrupt::Throw(error)) => {
                for branch in branches {
                    let controller = readable::controller_of(agent, branch);
                    controller_error(agent, controller, error)?;
                }
                let result = readable::cancel_stream(agent, stream, error)?;
                resolve(agent, cancel_promise, result)?;
                return Ok(Value::UNDEFINED);
            }
            Err(other) => return Err(other),
        }
    }
    for (index, chunk) in [(0, chunk), (1, second)] {
        if !canceled[index] {
            let controller = readable::controller_of(agent, branches[index]);
            controller_enqueue_steps(agent, controller, chunk)?;
        }
    }
    finish_tee_read(agent, tee)
}

fn finish_tee_read(agent: &mut Agent, tee: Value) -> JsResult<Value> {
    let again = {
        let state = tee_state(agent, tee);
        let mut state = state.borrow_mut();
        state.reading = false;
        state.read_again
    };
    if again[0] {
        tee_pull::<0>(agent, tee, &[])?;
    } else if again[1] {
        tee_pull::<1>(agent, tee, &[])?;
    }
    Ok(Value::UNDEFINED)
}

fn default_tee_close(agent: &mut Agent, data: Value, _: &[Value]) -> JsResult<Value> {
    let state = tee_state(agent, data);
    let (canceled, branches, cancel_promise) = {
        let mut state = state.borrow_mut();
        state.reading = false;
        (state.canceled, state.branches, state.cancel_promise)
    };
    let controllers = branches.map(|branch| readable::controller_of(agent, branch));
    for index in 0..2 {
        if !canceled[index] {
            controller_close_steps(agent, controllers[index])?;
        }
    }
    for controller in controllers {
        if !require(agent, controller).borrow().pending.is_empty() {
            respond(agent, controller, 0)?;
        }
    }
    if !canceled[0] || !canceled[1] {
        resolve(agent, cancel_promise, Value::UNDEFINED)?;
    }
    Ok(Value::UNDEFINED)
}

fn tee_read_error(agent: &mut Agent, data: Value, _: &[Value]) -> JsResult<Value> {
    tee_state(agent, data).borrow_mut().reading = false;
    Ok(Value::UNDEFINED)
}

fn pull_with_byob_reader(
    agent: &mut Agent,
    tee: Value,
    view: Value,
    for_second: bool,
) -> JsResult<()> {
    let state = tee_state(agent, tee);
    let (reader, stream) = {
        let state = state.borrow();
        (state.reader, state.stream)
    };
    let reader = if reader_state(agent, reader).is_some_and(|r| !r.borrow().byob) {
        readable::default_reader_release(agent, reader)?;
        let reader = acquire_byob_reader(agent, stream)?;
        state.borrow_mut().reader = reader;
        forward_reader_error(agent, tee, reader)?;
        reader
    } else {
        reader
    };
    let Some(view_slots) = agent.web_view(view) else {
        return agent.type_error("expected a BYOB request view");
    };
    let (chunk, close): (rustic_js::runtime::NativeFn, rustic_js::runtime::NativeFn) = if for_second
    {
        (byob_tee_chunk::<1>, byob_tee_close::<1>)
    } else {
        (byob_tee_chunk::<0>, byob_tee_close::<0>)
    };
    byob_reader_read(
        agent,
        reader,
        view_slots,
        1,
        Request::Steps(Steps {
            chunk,
            close,
            error: tee_read_error,
            data: tee,
        }),
    )
}

fn byob_tee_chunk<const BRANCH: usize>(
    agent: &mut Agent,
    data: Value,
    args: &[Value],
) -> JsResult<Value> {
    let callback = agent.new_host_closure(byob_tee_chunk_task::<BRANCH>, "", 1, &[data])?;
    agent.enqueue_microtask(Value::object(callback), arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

fn byob_tee_chunk_task<const BRANCH: usize>(
    agent: &mut Agent,
    _: Value,
    args: &[Value],
) -> JsResult<Value> {
    let tee = agent.host_capture(0);
    let chunk = arg(args, 0);
    let state = tee_state(agent, tee);
    let (canceled, branches, stream, cancel_promise) = {
        let mut state = state.borrow_mut();
        state.read_again = [false, false];
        (
            state.canceled,
            state.branches,
            state.stream,
            state.cancel_promise,
        )
    };
    let byob_canceled = canceled[BRANCH];
    let other_canceled = canceled[1 - BRANCH];
    let byob_controller = readable::controller_of(agent, branches[BRANCH]);
    let other_controller = readable::controller_of(agent, branches[1 - BRANCH]);
    if !other_canceled {
        let clone = match clone_as_uint8_array(agent, chunk) {
            Ok(clone) => clone,
            Err(Abrupt::Throw(error)) => {
                controller_error(agent, byob_controller, error)?;
                controller_error(agent, other_controller, error)?;
                let result = readable::cancel_stream(agent, stream, error)?;
                resolve(agent, cancel_promise, result)?;
                return Ok(Value::UNDEFINED);
            }
            Err(other) => return Err(other),
        };
        if !byob_canceled {
            respond_with_view_value(agent, byob_controller, chunk)?;
        }
        controller_enqueue_steps(agent, other_controller, clone)?;
    } else if !byob_canceled {
        respond_with_view_value(agent, byob_controller, chunk)?;
    }
    finish_tee_read(agent, tee)
}

fn respond_with_view_value(agent: &mut Agent, controller: Value, view: Value) -> JsResult<()> {
    let Some(view) = agent.web_view(view) else {
        return agent.type_error("expected an ArrayBufferView");
    };
    respond_with_new_view(agent, controller, view)
}

fn byob_tee_close<const BRANCH: usize>(
    agent: &mut Agent,
    data: Value,
    args: &[Value],
) -> JsResult<Value> {
    let chunk = arg(args, 0);
    let state = tee_state(agent, data);
    let (canceled, branches, cancel_promise) = {
        let mut state = state.borrow_mut();
        state.reading = false;
        (state.canceled, state.branches, state.cancel_promise)
    };
    let byob_canceled = canceled[BRANCH];
    let other_canceled = canceled[1 - BRANCH];
    let byob_controller = readable::controller_of(agent, branches[BRANCH]);
    let other_controller = readable::controller_of(agent, branches[1 - BRANCH]);
    if !byob_canceled {
        controller_close_steps(agent, byob_controller)?;
    }
    if !other_canceled {
        controller_close_steps(agent, other_controller)?;
    }
    if chunk != Value::UNDEFINED {
        if !byob_canceled {
            respond_with_view_value(agent, byob_controller, chunk)?;
        }
        if !other_canceled && !require(agent, other_controller).borrow().pending.is_empty() {
            respond(agent, other_controller, 0)?;
        }
    }
    if !byob_canceled || !other_canceled {
        resolve(agent, cancel_promise, Value::UNDEFINED)?;
    }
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
        let result = readable::cancel_stream(agent, stream, Value::object(composite))?;
        resolve(agent, cancel_promise, result)?;
    }
    Ok(cancel_promise)
}
