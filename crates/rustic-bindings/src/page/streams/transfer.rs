//! Transferable streams (WHATWG Streams §8): `ReadableStream`,
//! `WritableStream` and `TransformStream` transfer and transfer-receiving steps
//! backed by entangled `MessagePort` pairs and cross-realm transform streams.

use std::sync::Arc;

use rustic_js::runtime::{Abrupt, Agent, CloneError, HostRecord, JsResult, ObjectId, Value};

use super::pipe;
use super::readable;
use super::transform;
use super::writable;
use super::{
    Algorithm, Trace, arg, find, mark_handled, member, new_object, new_promise, rejected, resolve,
    resolved, transform as transform_promise,
};
use crate::dom_exception;
use crate::page::messaging::{self, PortCore};

const XREALM_READABLE: &str = "CrossRealmTransformReadable";
const XREALM_WRITABLE: &str = "CrossRealmTransformWritable";

const READABLE_TRANSFER: &str = "ReadableStream";
const WRITABLE_TRANSFER: &str = "WritableStream";
const TRANSFORM_TRANSFER: &str = "TransformStream";

enum StreamTransferHolder {
    Readable(Arc<PortCore>),
    Writable(Arc<PortCore>),
    Transform {
        readable: Arc<PortCore>,
        writable: Arc<PortCore>,
    },
}

struct CrossRealmReadable {
    port: Value,
    stream: Value,
    backpressure_promise: Value,
}

impl Trace for CrossRealmReadable {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.port);
        visit(self.stream);
        visit(self.backpressure_promise);
    }
}

struct CrossRealmWritable {
    port: Value,
    stream: Value,
    backpressure_promise: Value,
}

impl Trace for CrossRealmWritable {
    fn trace(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.port);
        visit(self.stream);
        visit(self.backpressure_promise);
    }
}

/// Whether `object` is a transferable stream (`Some(locked)`), or `None` if it
/// is not a stream. Returning `Some(true)` tells structured-clone to throw a
/// `DataCloneError` because the stream is locked.
pub(in crate::page) fn transferable(agent: &Agent, object: ObjectId) -> Option<bool> {
    let value = Value::object(object);
    if readable::is_readable_stream(agent, value) {
        return Some(readable::is_locked(agent, value));
    }
    if writable::stream_state(agent, value).is_some() {
        return Some(writable::is_locked(agent, value));
    }
    if transform::is_transform_stream(agent, value) {
        let [r, w] = transform::sides(agent, value);
        return Some(readable::is_locked(agent, r) || writable::is_locked(agent, w));
    }
    None
}

/// Transfer a `ReadableStream`, `WritableStream`, or `TransformStream` into an
/// agent-independent [`HostRecord`].
pub(in crate::page) fn transfer(
    agent: &mut Agent,
    object: ObjectId,
) -> Result<HostRecord, CloneError> {
    let value = Value::object(object);
    if readable::is_readable_stream(agent, value) {
        let core = transfer_readable(agent, value)?;
        return Ok(HostRecord {
            interface: READABLE_TRANSFER,
            data: Arc::new(StreamTransferHolder::Readable(core)),
        });
    }
    if writable::stream_state(agent, value).is_some() {
        let core = transfer_writable(agent, value)?;
        return Ok(HostRecord {
            interface: WRITABLE_TRANSFER,
            data: Arc::new(StreamTransferHolder::Writable(core)),
        });
    }
    if transform::is_transform_stream(agent, value) {
        let [r, w] = transform::sides(agent, value);
        if readable::is_locked(agent, r) || writable::is_locked(agent, w) {
            return Err(CloneError::DataClone(
                "cannot transfer a locked TransformStream".into(),
            ));
        }
        let readable_core = transfer_readable(agent, r)?;
        let writable_core = transfer_writable(agent, w)?;
        return Ok(HostRecord {
            interface: TRANSFORM_TRANSFER,
            data: Arc::new(StreamTransferHolder::Transform {
                readable: readable_core,
                writable: writable_core,
            }),
        });
    }
    Err(CloneError::DataClone("not a transferable stream".into()))
}

/// Materialize a transferred stream in the current realm.
pub(in crate::page) fn receive(
    agent: &mut Agent,
    record: &HostRecord,
) -> Result<Value, CloneError> {
    let Some(holder) = record.data.downcast_ref::<StreamTransferHolder>() else {
        return Err(CloneError::DataClone("not a transferred stream".into()));
    };
    match holder {
        StreamTransferHolder::Readable(core) => {
            let port = messaging::receive_port_core(agent, Arc::clone(core))?;
            super::rooted(agent, port, |agent| {
                set_up_cross_realm_readable(agent, port)
            })
            .map_err(CloneError::Abrupt)
        }
        StreamTransferHolder::Writable(core) => {
            let port = messaging::receive_port_core(agent, Arc::clone(core))?;
            super::rooted(agent, port, |agent| {
                set_up_cross_realm_writable(agent, port)
            })
            .map_err(CloneError::Abrupt)
        }
        StreamTransferHolder::Transform { readable, writable } => {
            let r_port = messaging::receive_port_core(agent, Arc::clone(readable))?;
            let r_stream = super::rooted(agent, r_port, |agent| {
                set_up_cross_realm_readable(agent, r_port)
            })?;
            super::rooted(agent, r_stream, |agent| {
                let w_port = messaging::receive_port_core(agent, Arc::clone(writable))
                    .map_err(|err| super::super::structured_clone::clone_abrupt(agent, err))?;
                let w_stream = super::rooted(agent, w_port, |agent| {
                    set_up_cross_realm_writable(agent, w_port)
                })?;
                super::rooted(agent, w_stream, |agent| {
                    transform::create_from_sides(agent, r_stream, w_stream)
                })
            })
            .map_err(CloneError::Abrupt)
        }
    }
}

fn transfer_readable(agent: &mut Agent, stream: Value) -> Result<Arc<PortCore>, CloneError> {
    if readable::is_locked(agent, stream) {
        return Err(CloneError::DataClone(
            "cannot transfer a locked ReadableStream".into(),
        ));
    }
    let [port1, port2] = messaging::create_entangled_ports(agent)?;
    let core = super::rooted(agent, port1, |agent| {
        super::rooted(agent, port2, |agent| {
            let writable = set_up_cross_realm_writable(agent, port1)?;
            super::rooted(agent, writable, |agent| {
                let promise = pipe::pipe_to(agent, stream, &[writable])?;
                mark_handled(agent, promise);
                Ok(())
            })
        })
    })
    .map_err(CloneError::Abrupt);
    core?;
    messaging::transfer_port_core(agent, port2)
}

fn transfer_writable(agent: &mut Agent, stream: Value) -> Result<Arc<PortCore>, CloneError> {
    if writable::is_locked(agent, stream) {
        return Err(CloneError::DataClone(
            "cannot transfer a locked WritableStream".into(),
        ));
    }
    let [port1, port2] = messaging::create_entangled_ports(agent)?;
    let core = super::rooted(agent, port1, |agent| {
        super::rooted(agent, port2, |agent| {
            let readable = set_up_cross_realm_readable(agent, port1)?;
            super::rooted(agent, readable, |agent| {
                let promise = pipe::pipe_to(agent, readable, &[stream])?;
                mark_handled(agent, promise);
                Ok(())
            })
        })
    })
    .map_err(CloneError::Abrupt);
    core?;
    messaging::transfer_port_core(agent, port2)
}

// ---- Cross-realm transform protocol (Streams §8.1, §8.2) -------------------

fn pack_and_post(agent: &mut Agent, port: Value, kind: &str, value: Value) -> JsResult<()> {
    let message = agent.new_object()?;
    super::rooted(agent, Value::object(message), |agent| {
        let type_key = agent.heap.key("type")?;
        let type_val = Value::string(agent.heap.alloc_str(kind)?);
        agent.set(message, type_key, type_val, true)?;
        let value_key = agent.heap.key("value")?;
        agent.set(message, value_key, value, true)?;
        messaging::post_message_on_port(agent, port, Value::object(message))
    })
}

fn pack_and_post_handling_error(
    agent: &mut Agent,
    port: Value,
    kind: &str,
    value: Value,
) -> JsResult<()> {
    match pack_and_post(agent, port, kind, value) {
        Ok(()) => Ok(()),
        Err(Abrupt::Throw(err)) => {
            let _ = pack_and_post(agent, port, "error", err);
            Err(Abrupt::Throw(err))
        }
        Err(other) => Err(other),
    }
}

fn install_port_handlers(
    agent: &mut Agent,
    port: Value,
    state: Value,
    on_message: rustic_js::runtime::NativeFn,
    on_error: rustic_js::runtime::NativeFn,
) -> JsResult<()> {
    let Some(port_obj) = port.as_object() else {
        return agent.type_error("expected a MessagePort");
    };
    let msg_cb = Value::object(agent.new_host_closure(on_message, "", 1, &[state])?);
    super::rooted(agent, msg_cb, |agent| {
        let key = agent.heap.key("onmessage")?;
        agent.set(port_obj, key, msg_cb, true)?;
        let err_cb = Value::object(agent.new_host_closure(on_error, "", 1, &[state])?);
        super::rooted(agent, err_cb, |agent| {
            let key = agent.heap.key("onmessageerror")?;
            agent.set(port_obj, key, err_cb, true)
        })
    })?;
    messaging::start_port(agent, port)
}

fn set_up_cross_realm_readable(agent: &mut Agent, port: Value) -> JsResult<Value> {
    let state = new_object(
        agent,
        XREALM_READABLE,
        agent.intrinsics.object_prototype,
        CrossRealmReadable {
            port,
            stream: Value::UNDEFINED,
            backpressure_promise: Value::UNDEFINED,
        },
    )?;
    super::rooted(agent, state, |agent| {
        let stream = readable::create_readable(
            agent,
            Algorithm::Noop,
            Algorithm::Native {
                run: xrealm_readable_pull,
                data: state,
            },
            Algorithm::Native {
                run: xrealm_readable_cancel,
                data: state,
            },
            0.0,
            Value::UNDEFINED,
        )?;
        find::<CrossRealmReadable>(agent, state, XREALM_READABLE)
            .expect("cross-realm readable state")
            .borrow_mut()
            .stream = stream;
        super::rooted(agent, stream, |agent| {
            install_port_handlers(
                agent,
                port,
                state,
                xrealm_readable_onmessage,
                xrealm_readable_onmessageerror,
            )?;
            Ok(stream)
        })
    })
}

fn xrealm_readable_pull(agent: &mut Agent, data: Value, _: &[Value]) -> JsResult<Value> {
    let state = find::<CrossRealmReadable>(agent, data, XREALM_READABLE)
        .expect("cross-realm readable state");
    let port = state.borrow().port;
    let promise = new_promise(agent)?;
    state.borrow_mut().backpressure_promise = promise;
    pack_and_post(agent, port, "pull", Value::UNDEFINED)?;
    Ok(promise)
}

fn xrealm_readable_cancel(agent: &mut Agent, data: Value, args: &[Value]) -> JsResult<Value> {
    let state = find::<CrossRealmReadable>(agent, data, XREALM_READABLE)
        .expect("cross-realm readable state");
    let port = state.borrow().port;
    let reason = arg(args, 0);
    let _ = pack_and_post_handling_error(agent, port, "error", reason);
    messaging::close_port(agent, port)?;
    resolved(agent, Value::UNDEFINED)
}

fn xrealm_readable_onmessage(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let data = agent.host_capture(0);
    let event = arg(args, 0);
    let payload = member(agent, event, "data")?;
    let kind_val = member(agent, payload, "type")?;
    let value = member(agent, payload, "value")?;
    let kind = agent.to_string(kind_val)?;
    let kind_str = agent.heap.string(kind).to_text();
    let state = find::<CrossRealmReadable>(agent, data, XREALM_READABLE)
        .expect("cross-realm readable state");
    let (port, stream) = {
        let s = state.borrow();
        (s.port, s.stream)
    };
    let controller = readable::controller_of(agent, stream);
    match kind_str.as_str() {
        "chunk" => {
            readable::controller_enqueue_steps(agent, controller, value)?;
            let bp = {
                let mut s = state.borrow_mut();
                let bp = s.backpressure_promise;
                s.backpressure_promise = Value::UNDEFINED;
                bp
            };
            if bp != Value::UNDEFINED {
                resolve(agent, bp, Value::UNDEFINED)?;
            }
        }
        "close" => {
            readable::controller_close_steps(agent, controller)?;
            let bp = {
                let mut s = state.borrow_mut();
                let bp = s.backpressure_promise;
                s.backpressure_promise = Value::UNDEFINED;
                bp
            };
            if bp != Value::UNDEFINED {
                resolve(agent, bp, Value::UNDEFINED)?;
            }
            messaging::close_port(agent, port)?;
        }
        "error" => {
            readable::controller_error_steps(agent, controller, value)?;
            let bp = {
                let mut s = state.borrow_mut();
                let bp = s.backpressure_promise;
                s.backpressure_promise = Value::UNDEFINED;
                bp
            };
            if bp != Value::UNDEFINED {
                resolve(agent, bp, Value::UNDEFINED)?;
            }
            messaging::close_port(agent, port)?;
        }
        _ => {}
    }
    Ok(Value::UNDEFINED)
}

fn xrealm_readable_onmessageerror(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let data = agent.host_capture(0);
    let state = find::<CrossRealmReadable>(agent, data, XREALM_READABLE)
        .expect("cross-realm readable state");
    let (port, stream) = {
        let s = state.borrow();
        (s.port, s.stream)
    };
    let error = dom_exception::new(
        agent,
        "DataCloneError",
        "failed to deserialize stream chunk",
    )?;
    let _ = pack_and_post(agent, port, "error", error);
    let controller = readable::controller_of(agent, stream);
    readable::controller_error_steps(agent, controller, error)?;
    messaging::close_port(agent, port)?;
    Ok(Value::UNDEFINED)
}

fn set_up_cross_realm_writable(agent: &mut Agent, port: Value) -> JsResult<Value> {
    let bp = new_promise(agent)?;
    let state = new_object(
        agent,
        XREALM_WRITABLE,
        agent.intrinsics.object_prototype,
        CrossRealmWritable {
            port,
            stream: Value::UNDEFINED,
            backpressure_promise: bp,
        },
    )?;
    super::rooted(agent, state, |agent| {
        let stream = writable::create_writable(
            agent,
            Algorithm::Noop,
            Algorithm::Native {
                run: xrealm_writable_write,
                data: state,
            },
            Algorithm::Native {
                run: xrealm_writable_close,
                data: state,
            },
            Algorithm::Native {
                run: xrealm_writable_abort,
                data: state,
            },
            1.0,
            Value::UNDEFINED,
        )?;
        find::<CrossRealmWritable>(agent, state, XREALM_WRITABLE)
            .expect("cross-realm writable state")
            .borrow_mut()
            .stream = stream;
        super::rooted(agent, stream, |agent| {
            install_port_handlers(
                agent,
                port,
                state,
                xrealm_writable_onmessage,
                xrealm_writable_onmessageerror,
            )?;
            Ok(stream)
        })
    })
}

fn xrealm_writable_do_write(agent: &mut Agent, state_val: Value, chunk: Value) -> JsResult<Value> {
    let state = find::<CrossRealmWritable>(agent, state_val, XREALM_WRITABLE)
        .expect("cross-realm writable state");
    let port = state.borrow().port;
    let next_bp = new_promise(agent)?;
    state.borrow_mut().backpressure_promise = next_bp;
    match pack_and_post_handling_error(agent, port, "chunk", chunk) {
        Ok(()) => resolved(agent, Value::UNDEFINED),
        Err(Abrupt::Throw(err)) => {
            messaging::close_port(agent, port)?;
            rejected(agent, err)
        }
        Err(other) => Err(other),
    }
}

fn xrealm_writable_write_after_bp(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let state_val = agent.host_capture(0);
    let chunk = agent.host_capture(1);
    xrealm_writable_do_write(agent, state_val, chunk)
}

fn xrealm_writable_write(agent: &mut Agent, data: Value, args: &[Value]) -> JsResult<Value> {
    let chunk = arg(args, 0);
    let state = find::<CrossRealmWritable>(agent, data, XREALM_WRITABLE)
        .expect("cross-realm writable state");
    let bp = state.borrow().backpressure_promise;
    if bp == Value::UNDEFINED {
        xrealm_writable_do_write(agent, data, chunk)
    } else {
        transform_promise(
            agent,
            bp,
            Some(xrealm_writable_write_after_bp),
            None,
            &[data, chunk],
        )
    }
}

fn xrealm_writable_close(agent: &mut Agent, data: Value, _: &[Value]) -> JsResult<Value> {
    let state = find::<CrossRealmWritable>(agent, data, XREALM_WRITABLE)
        .expect("cross-realm writable state");
    let port = state.borrow().port;
    pack_and_post(agent, port, "close", Value::UNDEFINED)?;
    messaging::close_port(agent, port)?;
    resolved(agent, Value::UNDEFINED)
}

fn xrealm_writable_abort(agent: &mut Agent, data: Value, args: &[Value]) -> JsResult<Value> {
    let state = find::<CrossRealmWritable>(agent, data, XREALM_WRITABLE)
        .expect("cross-realm writable state");
    let port = state.borrow().port;
    let reason = arg(args, 0);
    let _ = pack_and_post_handling_error(agent, port, "error", reason);
    messaging::close_port(agent, port)?;
    resolved(agent, Value::UNDEFINED)
}

fn xrealm_writable_onmessage(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let data = agent.host_capture(0);
    let event = arg(args, 0);
    let payload = member(agent, event, "data")?;
    let kind_val = member(agent, payload, "type")?;
    let value = member(agent, payload, "value")?;
    let kind = agent.to_string(kind_val)?;
    let kind_str = agent.heap.string(kind).to_text();
    let state = find::<CrossRealmWritable>(agent, data, XREALM_WRITABLE)
        .expect("cross-realm writable state");
    let (port, stream) = {
        let s = state.borrow();
        (s.port, s.stream)
    };
    match kind_str.as_str() {
        "pull" => {
            let bp = {
                let mut s = state.borrow_mut();
                let bp = s.backpressure_promise;
                s.backpressure_promise = Value::UNDEFINED;
                bp
            };
            if bp != Value::UNDEFINED {
                resolve(agent, bp, Value::UNDEFINED)?;
            }
        }
        "error" => {
            let controller = writable::controller_of_stream(agent, stream);
            writable::controller_error_if_needed(agent, controller, value)?;
            let bp = {
                let mut s = state.borrow_mut();
                let bp = s.backpressure_promise;
                s.backpressure_promise = Value::UNDEFINED;
                bp
            };
            if bp != Value::UNDEFINED {
                resolve(agent, bp, Value::UNDEFINED)?;
            }
            messaging::close_port(agent, port)?;
        }
        _ => {}
    }
    Ok(Value::UNDEFINED)
}

fn xrealm_writable_onmessageerror(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let data = agent.host_capture(0);
    let state = find::<CrossRealmWritable>(agent, data, XREALM_WRITABLE)
        .expect("cross-realm writable state");
    let (port, stream) = {
        let s = state.borrow();
        (s.port, s.stream)
    };
    let error = dom_exception::new(
        agent,
        "DataCloneError",
        "failed to deserialize stream message",
    )?;
    let _ = pack_and_post(agent, port, "error", error);
    let controller = writable::controller_of_stream(agent, stream);
    writable::controller_error_if_needed(agent, controller, error)?;
    messaging::close_port(agent, port)?;
    Ok(Value::UNDEFINED)
}
