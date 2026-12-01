//! `WebAssembly.Tag`, `WebAssembly.Exception` and `WebAssembly.JSTag`, and
//! the translation of exceptions at the JavaScript boundary (TD-234).
//!
//! A JavaScript exception that reaches a Wasm import call is raised in the
//! calling instance. A `WebAssembly.Exception` keeps its tag and payload;
//! any other value travels under `JSTag` with the value as its `externref`
//! payload. Either way the original value is the exception's origin, so an
//! exception that leaves Wasm again is the same JavaScript value. An
//! exception thrown in Wasm leaves as a new `WebAssembly.Exception`, or as
//! the payload itself when its tag is `JSTag`.

use rustic_wasm::{
    ExceptionTag, ExternalReference, HostValue, Reference, ThrownException, ValueType,
};

use super::super::events::PrivateArray;
use super::instance::root_value;
use super::*;

pub(super) const TAG: &str = "WebAssembly.Tag";
const EXCEPTION: &str = "WebAssembly.Exception";
const MAX_PARAMETERS: usize = 1000;

const EXTERNREF: ValueType = ValueType::Ref {
    nullable: true,
    heap_type: -17,
};

thread_local! {
    // Every Window on this thread shares the identity behind its JSTag
    // object. Realms cannot exchange exceptions, so it is never observable.
    static JS_TAG: ExceptionTag = ExceptionTag::new(&[EXTERNREF]);
}

fn js_tag() -> ExceptionTag {
    JS_TAG.with(Clone::clone)
}

/// The payload of a `WebAssembly.Exception` object.
struct Payload {
    tag: ExceptionTag,
    values: Vec<HostValue>,
}

pub(super) fn install(agent: &mut Agent, namespace: ObjectId) -> JsResult<()> {
    let proto = agent.new_object_with(Some(agent.intrinsics.object_prototype))?;
    tag(agent, proto, TAG)?;
    agent.install_host_interface_on(namespace, TAG, construct_tag, 1, proto, |_, _| Ok(()))?;

    let proto = agent.new_object_with(Some(agent.intrinsics.object_prototype))?;
    tag(agent, proto, EXCEPTION)?;
    define_method(agent, proto, "getArg", get_arg, 2)?;
    define_method(agent, proto, "is", is, 1)?;
    agent.install_host_interface_on(
        namespace,
        EXCEPTION,
        construct_exception,
        2,
        proto,
        |_, _| Ok(()),
    )?;

    let js = new_tag(agent, js_tag())?;
    let key = agent.heap.key("JSTag")?;
    agent.define_property_or_throw(
        namespace,
        key,
        PropertyDescriptor::data_with(js, false, true, false),
    )
}

fn new_tag(agent: &mut Agent, tag: ExceptionTag) -> JsResult<Value> {
    let proto = prototype(agent, TAG)?;
    let size = ExceptionTag::storage_bytes(tag.params().len());
    Ok(Value::object(agent.new_host_state(TAG, proto, tag, size)?))
}

/// The wrapper for a tag an instance defines.
pub(super) fn export(agent: &mut Agent, instance: Value, tag: ExceptionTag) -> JsResult<Value> {
    let wrapper = new_tag(agent, tag)?;
    with_root(agent, wrapper, |agent| {
        with_page(agent, |agent, page| {
            agent.weak_map_set(page.wasm_links, wrapper, instance)
        })
    })?;
    Ok(wrapper)
}

pub(super) fn find(agent: &Agent, value: Value) -> Option<Rc<ExceptionTag>> {
    agent.host_state(value.as_object()?, TAG)
}

fn construct_tag(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(target) = agent.new_target() else {
        return agent.type_error("WebAssembly.Tag requires new");
    };
    let Some(descriptor) = arg(args, 0).as_object() else {
        return agent.type_error("WebAssembly.Tag requires a descriptor");
    };
    let key = agent.heap.key("parameters")?;
    let parameters = agent.get(descriptor, key)?;
    let names = PrivateArray::new(agent, &[])?;
    let count = with_root(agent, names.value(), |agent| {
        let key = PropertyKey::Symbol(agent.symbols.iterator);
        let Some(method) = agent.get_method(parameters, key)? else {
            return agent.type_error("WebAssembly.Tag parameters must be a sequence");
        };
        let mut count = 0u32;
        agent.iterate_values_with_method(parameters, method, |agent, value| {
            agent.check_native_work()?;
            if count as usize >= MAX_PARAMETERS {
                return agent.type_error("too many WebAssembly.Tag parameters");
            }
            names.set(agent, count, value)?;
            count += 1;
            Ok(true)
        })?;
        Ok(count)
    })?;
    let mut params = Vec::new();
    params
        .try_reserve_exact(count as usize)
        .map_err(|_| OutOfMemory)?;
    for index in 0..count {
        let name = names.get(agent, index)?;
        params.push(global::value_type(agent, name)?);
    }
    let proto = agent.host_prototype_from_new_target(TAG, target)?;
    let tag = ExceptionTag::new(&params);
    let size = ExceptionTag::storage_bytes(params.len());
    Ok(Value::object(agent.new_host_state(TAG, proto, tag, size)?))
}

fn construct_exception(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(target) = agent.new_target() else {
        return agent.type_error("WebAssembly.Exception requires new");
    };
    let Some(tag) = find(agent, arg(args, 0)) else {
        return agent.type_error("WebAssembly.Exception requires a WebAssembly.Tag");
    };
    if tag.same(&js_tag()) {
        return agent.type_error("WebAssembly.JSTag exceptions cannot be constructed");
    }
    let payload = arg(args, 1);
    let items = PrivateArray::new(agent, &[])?;
    let values = with_root(agent, items.value(), |agent| {
        let key = PropertyKey::Symbol(agent.symbols.iterator);
        let Some(method) = agent.get_method(payload, key)? else {
            return agent.type_error("WebAssembly.Exception payload must be a sequence");
        };
        let mut count = 0u32;
        agent.iterate_values_with_method(payload, method, |agent, value| {
            agent.check_native_work()?;
            if count as usize > tag.params().len() {
                return Ok(false);
            }
            items.set(agent, count, value)?;
            count += 1;
            Ok(true)
        })?;
        if count as usize != tag.params().len() {
            return agent.type_error("WebAssembly.Exception payload has the wrong length");
        }
        let mut values = Vec::new();
        values
            .try_reserve_exact(tag.params().len())
            .map_err(|_| OutOfMemory)?;
        for (index, &ty) in (0..count).zip(tag.params()) {
            let value = items.get(agent, index)?;
            if !HostValue::supports_extended(ty) {
                return agent.type_error("unsupported WebAssembly.Exception payload type");
            }
            values.push(host::to_host_value(agent, value, ty)?);
        }
        Ok(values)
    })?;
    let options = arg(args, 2);
    let trace = if let Some(options) = options.as_object() {
        let key = agent.heap.key("traceStack")?;
        let value = agent.get(options, key)?;
        agent.to_boolean(value)
    } else if options == Value::UNDEFINED || options == Value::NULL {
        false
    } else {
        return agent.type_error("WebAssembly.Exception options must be an object");
    };
    let proto = agent.host_prototype_from_new_target(EXCEPTION, target)?;
    let object = new_exception(agent, proto, (*tag).clone(), values)?;
    if trace {
        with_root(agent, object, |agent| {
            let key = agent.heap.key("stack")?;
            let stack = agent.string("")?;
            agent.define_property_or_throw(
                object.as_object().expect("exception object"),
                key,
                PropertyDescriptor::data_with(stack, true, false, true),
            )
        })?;
    }
    Ok(object)
}

fn new_exception(
    agent: &mut Agent,
    proto: ObjectId,
    tag: ExceptionTag,
    values: Vec<HostValue>,
) -> JsResult<Value> {
    let size = values.capacity() * size_of::<HostValue>() + size_of::<Payload>();
    Ok(Value::object(agent.new_traced_host_state(
        EXCEPTION,
        proto,
        Payload { tag, values },
        size,
        Some(trace_payload),
    )?))
}

fn trace_payload(state: &dyn std::any::Any, mark: &mut dyn FnMut(Value)) {
    let payload = state.downcast_ref::<Payload>().expect("exception payload");
    for value in &payload.values {
        if let Some(root) = value.host_root() {
            mark(root_value(root));
        }
    }
}

fn payload(agent: &mut Agent, this: Value) -> JsResult<Rc<Payload>> {
    match this
        .as_object()
        .and_then(|id| agent.host_state::<Payload>(id, EXCEPTION))
    {
        Some(payload) => Ok(payload),
        None => agent.type_error("invalid WebAssembly.Exception receiver"),
    }
}

fn require_tag(agent: &mut Agent, value: Value) -> JsResult<Rc<ExceptionTag>> {
    match find(agent, value) {
        Some(tag) => Ok(tag),
        None => agent.type_error("expected a WebAssembly.Tag"),
    }
}

fn is(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let payload = payload(agent, this)?;
    let tag = require_tag(agent, arg(args, 0))?;
    Ok(Value::boolean(payload.tag.same(&tag)))
}

fn get_arg(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let payload = payload(agent, this)?;
    let tag = require_tag(agent, arg(args, 0))?;
    let index = crate::webidl::to_unsigned_long(
        agent,
        arg(args, 1),
        crate::webidl::IntegerConversion::EnforceRange,
    )?;
    if !payload.tag.same(&tag) {
        return agent.type_error("WebAssembly.Exception has a different tag");
    }
    let Some(&value) = payload.values.get(index as usize) else {
        return Err(agent.throw(
            rustic_js::runtime::ErrorKind::RangeError,
            "WebAssembly.Exception argument index out of range",
        ));
    };
    host::to_js_value(agent, value)
}

/// The exception to raise in Wasm for a JavaScript throw of `value`.
pub(super) fn from_js(agent: &Agent, value: Value) -> ThrownException {
    let origin = Some(ExternalReference::new(value.host_identity()));
    match value
        .as_object()
        .and_then(|id| agent.host_state::<Payload>(id, EXCEPTION))
    {
        Some(payload) => ThrownException {
            tag: payload.tag.clone(),
            values: payload.values.clone(),
            origin,
        },
        None => ThrownException {
            tag: js_tag(),
            values: vec![HostValue::Ref(if value == Value::NULL {
                Reference::NullExtern
            } else {
                Reference::Extern(ExternalReference::new(value.host_identity()))
            })],
            origin,
        },
    }
}

/// The JavaScript value to throw for an exception that left Wasm.
pub(super) fn to_js(agent: &mut Agent, thrown: ThrownException) -> JsResult<Value> {
    if let Some(origin) = thrown.origin {
        return Ok(Value::from_host_identity(origin.identity()));
    }
    // Keep payload references live while the wrapper is allocated.
    let roots = thrown.values.clone();
    let mut roots = roots.iter().filter_map(HostValue::host_root);
    host::with_reference_roots(agent, &mut roots, |agent| {
        if thrown.tag.same(&js_tag()) {
            return host::to_js_value(agent, thrown.values[0]);
        }
        let proto = prototype(agent, EXCEPTION)?;
        new_exception(agent, proto, thrown.tag, thrown.values)
    })
}
