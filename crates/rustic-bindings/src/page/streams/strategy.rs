//! Queuing strategies (Streams §7): `ByteLengthQueuingStrategy`,
//! `CountQueuingStrategy` and the `QueuingStrategy` dictionary.

use rustic_js::runtime::{Agent, JsResult, PropertyDescriptor, Value};

use super::{Trace, arg, member, new_object, range_error, this};

const BYTE_LENGTH: &str = "ByteLengthQueuingStrategy";
const COUNT: &str = "CountQueuingStrategy";

struct Strategy {
    high_water_mark: f64,
}

impl Trace for Strategy {
    fn trace(&self, _: &mut dyn FnMut(Value)) {}
}

/// A converted `QueuingStrategy` dictionary.
#[derive(Clone, Copy, Debug)]
pub(super) struct QueuingStrategy {
    /// `highWaterMark` if present (already a Number).
    pub(super) high_water_mark: Option<f64>,
    /// `size` if present (a callable).
    pub(super) size: Value,
}

/// Web IDL conversion of `QueuingStrategy` (members in order).
pub(super) fn convert(agent: &mut Agent, value: Value) -> JsResult<QueuingStrategy> {
    if !value.is_nullish() && value.as_object().is_none() {
        return agent.type_error("the queuing strategy must be an object");
    }
    let high_water_mark = member(agent, value, "highWaterMark")?;
    let high_water_mark = if high_water_mark == Value::UNDEFINED {
        None
    } else {
        Some(agent.to_number(high_water_mark)?)
    };
    let size = member(agent, value, "size")?;
    if size != Value::UNDEFINED && !agent.is_callable(size) {
        return agent.type_error("the strategy size must be a function");
    }
    Ok(QueuingStrategy {
        high_water_mark,
        size,
    })
}

/// `ExtractHighWaterMark(strategy, defaultHWM)`.
pub(super) fn high_water_mark(
    agent: &mut Agent,
    strategy: &QueuingStrategy,
    default: f64,
) -> JsResult<f64> {
    match strategy.high_water_mark {
        None => Ok(default),
        Some(mark) if mark.is_nan() || mark < 0.0 => {
            range_error(agent, "the high water mark must be a non-negative number")
        }
        Some(mark) => Ok(mark),
    }
}

/// Call a strategy size algorithm (`undefined` sizes every chunk as one).
pub(super) fn size_of(agent: &mut Agent, size: Value, chunk: Value) -> JsResult<f64> {
    if size == Value::UNDEFINED {
        return Ok(1.0);
    }
    let result = agent.call(size, Value::UNDEFINED, &[chunk])?;
    agent.to_number(result)
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    for (interface, size, length) in [
        (
            BYTE_LENGTH,
            byte_length_size as rustic_js::runtime::NativeFn,
            1,
        ),
        (COUNT, count_size, 0),
    ] {
        let constructor = if interface == COUNT {
            construct::<true> as rustic_js::runtime::NativeFn
        } else {
            construct::<false>
        };
        super::install_plain(
            agent,
            interface,
            constructor,
            1,
            &[("highWaterMark", "get highWaterMark", high_water_mark_getter)],
            &[],
        )?;
        // `size` returns the same function every time: it is captured by
        // the getter.
        let function = agent.new_native_function(size, "size", length)?;
        let getter =
            agent.new_host_closure(size_getter, "get size", 0, &[Value::object(function)])?;
        let prototype = super::prototype(agent, interface)?;
        let key = agent.heap.key("size")?;
        agent.define_property_or_throw(
            prototype,
            key,
            PropertyDescriptor::accessor(Value::object(getter), Value::UNDEFINED, true, true),
        )?;
    }
    Ok(())
}

fn construct<const COUNTING: bool>(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let interface = if COUNTING { COUNT } else { BYTE_LENGTH };
    let Some(target) = agent.new_target() else {
        return agent.type_error(&format!("{interface} requires construction"));
    };
    let init = arg(args, 0);
    let Some(init_object) = init.as_object() else {
        return agent.type_error("QueuingStrategyInit must be an object");
    };
    let key = agent.heap.key("highWaterMark")?;
    let mark = agent.get(init_object, key)?;
    if mark == Value::UNDEFINED {
        return agent.type_error("highWaterMark is required");
    }
    let high_water_mark = agent.to_number(mark)?;
    let prototype = agent.host_prototype_from_new_target(interface, target)?;
    new_object(agent, interface, prototype, Strategy { high_water_mark })
}

fn high_water_mark_getter(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let state = super::find::<Strategy>(agent, receiver, COUNT)
        .or_else(|| super::find::<Strategy>(agent, receiver, BYTE_LENGTH));
    match state {
        Some(state) => Ok(Value::number(state.borrow().high_water_mark)),
        None => {
            let _ = this::<Strategy>(agent, receiver, COUNT)?;
            unreachable!("this() reports the brand error")
        }
    }
}

fn size_getter(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let branded = super::find::<Strategy>(agent, receiver, COUNT).is_some()
        || super::find::<Strategy>(agent, receiver, BYTE_LENGTH).is_some();
    if !branded {
        return agent.type_error("expected a queuing strategy");
    }
    Ok(agent.host_capture(0))
}

fn byte_length_size(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    // GetV(chunk, "byteLength"): primitives are boxed, null and
    // undefined throw.
    let chunk = agent.to_object(arg(args, 0))?;
    let key = agent.heap.key("byteLength")?;
    agent.get(chunk, key)
}

fn count_size(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(1.0))
}
