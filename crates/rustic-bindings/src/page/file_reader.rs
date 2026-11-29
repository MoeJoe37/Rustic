//! `FileReader` (FileAPI §6): asynchronous reads of a Blob as an
//! ArrayBuffer, binary string, text or data URL.
//!
//! A Blob's bytes are already in memory, so a read runs as queued tasks:
//! `loadstart`, one `progress` when there are bytes, then the result with
//! `load` and `loadend`. Each read has a generation number; `abort()` and a
//! later read retire the tasks of an earlier one.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use rustic_js::runtime::{Abrupt, Agent, JsResult, PropertyDescriptor, Value};

use super::blob;
use super::events::{self, define_method, fire_at_object, progress_event, with_root};
use super::{install_interface, required_arg};
use crate::webidl::to_usv_string;

const READER: &str = "FileReader";
const EMPTY: u8 = 0;
const LOADING: u8 = 1;
const DONE: u8 = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    ArrayBuffer,
    BinaryString,
    Text,
    DataUrl,
}

enum Step {
    LoadStart,
    Progress,
    Finish,
    /// `loadend` after `load`, with the bytes read.
    LoadEnd(f64),
}

struct Pending {
    generation: u32,
    step: Step,
}

/// What a read takes from its Blob.
struct Source {
    bytes: Rc<blob::Data>,
    format: Format,
    encoding: Option<String>,
}

struct Reader {
    state: Cell<u8>,
    generation: Cell<u32>,
    result: Cell<Value>,
    error: Cell<Value>,
    source: RefCell<Option<Source>>,
    steps: RefCell<VecDeque<Pending>>,
}

fn trace_reader(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    if let Some(reader) = state.downcast_ref::<Reader>() {
        visit(reader.result.get());
        visit(reader.error.get());
    }
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        READER,
        Some(events::TARGET),
        construct,
        0,
        &[
            ("readyState", "get readyState", ready_state),
            ("result", "get result", result),
            ("error", "get error", error),
        ],
        |agent, proto| {
            define_method(agent, proto, "readAsArrayBuffer", read::<0>, 1)?;
            define_method(agent, proto, "readAsBinaryString", read::<1>, 1)?;
            define_method(agent, proto, "readAsText", read::<2>, 1)?;
            define_method(agent, proto, "readAsDataURL", read::<3>, 1)?;
            define_method(agent, proto, "abort", abort, 0)?;
            constants(agent, proto)?;
            events::install_named_handlers(
                agent,
                proto,
                &["loadstart", "progress", "load", "abort", "error", "loadend"],
            )
        },
    )?;
    let constructor = {
        let global = agent.intrinsics.global;
        let key = agent.heap.key(READER)?;
        agent.get(global, key)?
    };
    if let Some(constructor) = constructor.as_object() {
        constants(agent, constructor)?;
    }
    Ok(())
}

fn constants(agent: &mut Agent, target: rustic_js::runtime::ObjectId) -> JsResult<()> {
    for (name, value) in [("EMPTY", EMPTY), ("LOADING", LOADING), ("DONE", DONE)] {
        let key = agent.heap.key(name)?;
        agent.define_property_or_throw(
            target,
            key,
            PropertyDescriptor::data_with(Value::number(f64::from(value)), false, true, false),
        )?;
    }
    Ok(())
}

fn construct(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("FileReader requires new");
    };
    let proto = agent.host_prototype_from_new_target(READER, new_target)?;
    let reader = Reader {
        state: Cell::new(EMPTY),
        generation: Cell::new(0),
        result: Cell::new(Value::NULL),
        error: Cell::new(Value::NULL),
        source: RefCell::default(),
        steps: RefCell::default(),
    };
    let object =
        Value::object(agent.new_traced_host_state(READER, proto, reader, 0, Some(trace_reader))?);
    with_root(agent, object, |agent| {
        events::register_target(agent, object)?;
        Ok(object)
    })
}

fn reader(agent: &Agent, value: Value) -> Option<Rc<Reader>> {
    agent.host_state(value.as_object()?, READER)
}

fn this_reader(agent: &mut Agent, value: Value) -> JsResult<Rc<Reader>> {
    match reader(agent, value) {
        Some(reader) => Ok(reader),
        None => agent.type_error("expected a FileReader"),
    }
}

fn ready_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        this_reader(agent, this)?.state.get(),
    )))
}

fn result(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(this_reader(agent, this)?.result.get())
}

fn error(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(this_reader(agent, this)?.error.get())
}

fn invalid_state(agent: &mut Agent, message: &str) -> Abrupt {
    match crate::dom_exception::new(agent, "InvalidStateError", message) {
        Ok(exception) => Abrupt::Throw(exception),
        Err(abrupt) => abrupt,
    }
}

/// `readAs…(blob)`: FileAPI "read operation".
fn read<const FORMAT: u8>(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = this_reader(agent, this)?;
    let input = required_arg(agent, args, 0)?;
    let Some(data) = blob::find(agent, input) else {
        return agent.type_error("FileReader reads need a Blob");
    };
    let format = match FORMAT {
        0 => Format::ArrayBuffer,
        1 => Format::BinaryString,
        2 => Format::Text,
        _ => Format::DataUrl,
    };
    let encoding = match args.get(1).copied() {
        Some(value) if format == Format::Text && value != Value::UNDEFINED => {
            Some(to_usv_string(agent, value)?)
        }
        _ => None,
    };
    if state.state.get() == LOADING {
        return Err(invalid_state(agent, "the FileReader is already reading"));
    }
    state.state.set(LOADING);
    state.result.set(Value::NULL);
    state.error.set(Value::NULL);
    let generation = state.generation.get().wrapping_add(1);
    state.generation.set(generation);
    *state.source.borrow_mut() = Some(Source {
        bytes: Rc::clone(&data),
        format,
        encoding,
    });
    let mut steps = vec![Step::LoadStart];
    if !data.bytes.is_empty() {
        steps.push(Step::Progress);
    }
    steps.push(Step::Finish);
    for step in steps {
        state
            .steps
            .borrow_mut()
            .push_back(Pending { generation, step });
        if !super::window::queue_native_task(agent, run_step, this)? {
            // Without an event loop, run the read to completion now.
            state.steps.borrow_mut().clear();
            state.state.set(DONE);
            let value = package(agent, this, &state)?;
            state.result.set(value);
            break;
        }
    }
    Ok(Value::UNDEFINED)
}

fn fire(agent: &mut Agent, target: Value, kind: &str, loaded: f64, total: f64) -> JsResult<()> {
    let event = progress_event(agent, kind, true, loaded, total)?;
    fire_at_object(agent, target, event).map(drop)
}

fn run_step(agent: &mut Agent, target: Value) -> JsResult<()> {
    let Some(state) = reader(agent, target) else {
        return Ok(());
    };
    let Some(pending) = state.steps.borrow_mut().pop_front() else {
        return Ok(());
    };
    if pending.generation != state.generation.get() {
        return Ok(());
    }
    if let Step::LoadEnd(total) = pending.step {
        return fire(agent, target, "loadend", total, total);
    }
    if state.state.get() != LOADING {
        return Ok(());
    }
    let total = state
        .source
        .borrow()
        .as_ref()
        .map_or(0.0, |source| source.bytes.bytes.len() as f64);
    match pending.step {
        Step::LoadStart => fire(agent, target, "loadstart", 0.0, total),
        Step::Progress => fire(agent, target, "progress", total, total),
        Step::LoadEnd(_) => Ok(()),
        Step::Finish => {
            state.state.set(DONE);
            let value = package(agent, target, &state)?;
            state.result.set(value);
            state.source.borrow_mut().take();
            fire(agent, target, "load", total, total)?;
            // `loadend` follows unless a `load` listener started another
            // read. It runs as a task of its own so the microtasks a `load`
            // listener queued run first, as the per-callback checkpoint
            // that the event loop lacks would do (TD-256).
            if state.state.get() != LOADING {
                state.steps.borrow_mut().push_back(Pending {
                    generation: pending.generation,
                    step: Step::LoadEnd(total),
                });
                if !super::window::queue_native_task(agent, run_step, target)? {
                    state.steps.borrow_mut().clear();
                    fire(agent, target, "loadend", total, total)?;
                }
            }
            Ok(())
        }
    }
}

/// FileAPI "package data".
fn package(agent: &mut Agent, target: Value, state: &Reader) -> JsResult<Value> {
    let Some(source) = state.source.borrow_mut().take() else {
        return Ok(Value::NULL);
    };
    let bytes = &source.bytes.bytes;
    match source.format {
        Format::ArrayBuffer => {
            let owner = target.as_object().expect("a FileReader");
            agent.new_web_array_buffer(owner, bytes)
        }
        Format::BinaryString => {
            let units: Vec<u16> = bytes.iter().map(|&byte| u16::from(byte)).collect();
            agent.string_from(rustic_js::runtime::JsStr::from_units(&units))
        }
        Format::Text => {
            let label = source
                .encoding
                .as_deref()
                .and_then(rustic_encoding::Encoding::for_label)
                .or_else(|| {
                    charset(&source.bytes.media_type).and_then(rustic_encoding::Encoding::for_label)
                })
                .unwrap_or(rustic_encoding::Encoding::Utf8);
            let text = rustic_encoding::decode(bytes, label).text;
            agent.string(&text)
        }
        Format::DataUrl => {
            let media = if source.bytes.media_type.is_empty() {
                "application/octet-stream"
            } else {
                source.bytes.media_type.as_str()
            };
            let text = format!("data:{media};base64,{}", base64(bytes));
            agent.string(&text)
        }
    }
}

/// The `charset` parameter of a MIME type, if any.
fn charset(media_type: &str) -> Option<&str> {
    media_type.split(';').skip(1).find_map(|parameter| {
        let (name, value) = parameter.split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| value.trim().trim_matches('"'))
    })
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for (index, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if index <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> shift & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// `abort()`.
fn abort(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = this_reader(agent, this)?;
    match state.state.get() {
        EMPTY | DONE => {
            state.result.set(Value::NULL);
            return Ok(Value::UNDEFINED);
        }
        _ => {}
    }
    state.state.set(DONE);
    state.result.set(Value::NULL);
    state.source.borrow_mut().take();
    state.steps.borrow_mut().clear();
    state.generation.set(state.generation.get().wrapping_add(1));
    fire(agent, this, "abort", 0.0, 0.0)?;
    if state.state.get() != LOADING {
        fire(agent, this, "loadend", 0.0, 0.0)?;
    }
    Ok(Value::UNDEFINED)
}
