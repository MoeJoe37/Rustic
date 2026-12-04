//! `MessageEvent` (HTML §9.4.3), `CloseEvent` (WebSockets §5),
//! `ProgressEvent` and `PageTransitionEvent` (HTML §7.4.6.1), with helpers
//! that create them trusted for native callers (WebSockets, message ports,
//! `postMessage`, the back/forward cache).
//!
//! The event-specific fields live in the event record's extra slot behind a
//! tag: `[MESSAGE, data, origin, lastEventId, source, ports]` and
//! `[CLOSE, wasClean, code, reason]`, `[PAGE_TRANSITION, persisted]`. `ports` is one frozen array, returned
//! by every read of the attribute.
//!
//! [HTML §9.4.3]: https://html.spec.whatwg.org/multipage/comms.html#the-messageevent-interface
//! [WebSockets §5]: https://websockets.spec.whatwg.org/#the-closeevent-interface

use rustic_js::runtime::{Agent, IntegrityLevel, JsResult, Value};

use crate::webidl::{
    DomStringConversion, IntegerConversion, coerce_string, from_dom_string, to_dom_string,
    to_unsigned_long, to_usv_string,
};

use super::super::{install_interface, required_arg, with_page};
use super::state::{self, Event};
use super::{PrivateArray, define_method, option, with_root};

pub(in crate::page) const MESSAGE_EVENT: &str = "MessageEvent";
pub(in crate::page) const CLOSE_EVENT: &str = "CloseEvent";
pub(in crate::page) const PROGRESS_EVENT: &str = "ProgressEvent";
pub(in crate::page) const PAGE_TRANSITION_EVENT: &str = "PageTransitionEvent";

const MESSAGE: f64 = 1.0;
const CLOSE: f64 = 2.0;
const PROGRESS: f64 = 3.0;
const PAGE_TRANSITION: f64 = 4.0;

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        MESSAGE_EVENT,
        Some("Event"),
        construct_message,
        1,
        &[
            ("data", "get data", message_field::<1>),
            ("origin", "get origin", message_field::<2>),
            ("lastEventId", "get lastEventId", message_field::<3>),
            ("source", "get source", message_field::<4>),
            ("ports", "get ports", message_field::<5>),
        ],
        |agent, proto| define_method(agent, proto, "initMessageEvent", init_message_event, 1),
    )?;
    install_interface(
        agent,
        CLOSE_EVENT,
        Some("Event"),
        construct_close,
        1,
        &[
            ("wasClean", "get wasClean", close_field::<1>),
            ("code", "get code", close_field::<2>),
            ("reason", "get reason", close_field::<3>),
        ],
        |_, _| Ok(()),
    )?;
    install_interface(
        agent,
        PROGRESS_EVENT,
        Some("Event"),
        construct_progress,
        1,
        &[
            (
                "lengthComputable",
                "get lengthComputable",
                progress_field::<1>,
            ),
            ("loaded", "get loaded", progress_field::<2>),
            ("total", "get total", progress_field::<3>),
        ],
        |_, _| Ok(()),
    )?;
    install_interface(
        agent,
        PAGE_TRANSITION_EVENT,
        Some("Event"),
        construct_page_transition,
        1,
        &[("persisted", "get persisted", page_transition_field::<1>)],
        |_, _| Ok(()),
    )
}

/// Whether `value` may be a `MessageEvent` source: the Window or a
/// `MessagePort`.
fn is_message_source(agent: &mut Agent, value: Value) -> JsResult<bool> {
    if is_message_port(agent, value) {
        return Ok(true);
    }
    with_page(agent, |agent, page| {
        Ok(value == page.window || value.as_object() == Some(agent.global_this()))
    })
}

/// Whether `value` is a `MessagePort`.
fn is_message_port(agent: &mut Agent, value: Value) -> bool {
    crate::page::messaging::is_port(agent, value)
}

fn frozen_ports(agent: &mut Agent, ports: &[Value]) -> JsResult<Value> {
    let array = agent.create_array_from_list(ports)?;
    agent.set_integrity_level(array, IntegrityLevel::Frozen)?;
    Ok(Value::object(array))
}

fn convert_source(agent: &mut Agent, value: Value) -> JsResult<Value> {
    if value.is_nullish() {
        return Ok(Value::NULL);
    }
    if !is_message_source(agent, value)? && !is_message_port(agent, value) {
        return agent.type_error("MessageEvent source must be a Window or MessagePort");
    }
    Ok(value)
}

fn convert_ports(agent: &mut Agent, value: Value) -> JsResult<Vec<Value>> {
    let mut ports = Vec::new();
    if value == Value::UNDEFINED {
        return Ok(ports);
    }
    if value.as_object().is_none() {
        return agent.type_error("MessageEvent ports must be a sequence");
    }
    agent.iterate_values(value, |agent, port| {
        if !is_message_port(agent, port) {
            return agent.type_error("MessageEvent ports must be MessagePort objects");
        }
        ports
            .try_reserve(1)
            .map_err(|_| rustic_js::runtime::Abrupt::OutOfMemory)?;
        ports.push(port);
        Ok(true)
    })?;
    Ok(ports)
}

fn dom_string(agent: &mut Agent, value: Value) -> JsResult<Value> {
    let text = to_dom_string(agent, value, DomStringConversion::Default)?;
    from_dom_string(agent, &text)
}

fn usv_string(agent: &mut Agent, value: Value) -> JsResult<Value> {
    let text = to_usv_string(agent, value)?;
    agent.string(&text)
}

fn construct_message(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("MessageEvent constructor requires new");
    };
    let event_type = required_arg(agent, args, 0)?;
    let event_type = Value::string(coerce_string(agent, event_type)?);
    with_root(agent, event_type, |agent| {
        let options = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        let (flags, _) = state::init_options::<false>(agent, options)?;
        let empty = agent.string("")?;
        let extra = PrivateArray::new(
            agent,
            &[
                Value::number(MESSAGE),
                Value::NULL,
                empty,
                empty,
                Value::NULL,
                Value::NULL,
            ],
        )?;
        with_root(agent, extra.value(), |agent| {
            let mut ports = Vec::new();
            // MessageEventInit members in Web IDL order: data, lastEventId,
            // origin, ports, source.
            if let Some(object) = options.as_object() {
                let data = option(agent, object, "data")?;
                if data != Value::UNDEFINED {
                    extra.set(agent, 1, data)?;
                }
                let last_event_id = option(agent, object, "lastEventId")?;
                if last_event_id != Value::UNDEFINED {
                    let value = dom_string(agent, last_event_id)?;
                    extra.set(agent, 3, value)?;
                }
                let origin = option(agent, object, "origin")?;
                if origin != Value::UNDEFINED {
                    let value = usv_string(agent, origin)?;
                    extra.set(agent, 2, value)?;
                }
                let value = option(agent, object, "ports")?;
                ports = convert_ports(agent, value)?;
                let source = option(agent, object, "source")?;
                let source = convert_source(agent, source)?;
                extra.set(agent, 4, source)?;
            }
            let ports = frozen_ports(agent, &ports)?;
            extra.set(agent, 5, ports)?;
            let prototype = agent.host_prototype_from_new_target(MESSAGE_EVENT, new_target)?;
            state::create(
                agent,
                prototype,
                event_type,
                flags,
                Value::NULL,
                extra.value(),
            )
        })
    })
}

fn fields(agent: &mut Agent, this: Value, tag: f64, interface: &str) -> JsResult<PrivateArray> {
    let event = Event::receiver(agent, this)?;
    let extra = event.extra_value(agent)?;
    if let Some(fields) = PrivateArray::from_value(extra) {
        if fields.get(agent, 0)? == Value::number(tag) {
            return Ok(fields);
        }
    }
    agent.type_error(&format!("expected a {interface} receiver"))
}

fn message_field<const SLOT: u32>(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    fields(agent, this, MESSAGE, MESSAGE_EVENT)?.get(agent, SLOT)
}

fn init_message_event(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let extra = fields(agent, this, MESSAGE, MESSAGE_EVENT)?;
    let event = Event::receiver(agent, this)?;
    let arg = |index: usize| args.get(index).copied().unwrap_or(Value::UNDEFINED);
    let event_type = required_arg(agent, args, 0)?;
    let event_type = Value::string(coerce_string(agent, event_type)?);
    with_root(agent, event_type, |agent| {
        let bubbles = agent.to_boolean(arg(1));
        let cancelable = agent.to_boolean(arg(2));
        let data = if arg(3) == Value::UNDEFINED {
            Value::NULL
        } else {
            arg(3)
        };
        let origin = if arg(4) == Value::UNDEFINED {
            agent.string("")?
        } else {
            usv_string(agent, arg(4))?
        };
        with_root(agent, origin, |agent| {
            let last_event_id = if arg(5) == Value::UNDEFINED {
                agent.string("")?
            } else {
                dom_string(agent, arg(5))?
            };
            with_root(agent, last_event_id, |agent| {
                let source = convert_source(agent, arg(6))?;
                let ports = convert_ports(agent, arg(7))?;
                if event.is_dispatching(agent)? {
                    return Ok(Value::UNDEFINED);
                }
                let ports = frozen_ports(agent, &ports)?;
                event.init(agent, event_type, bubbles, cancelable)?;
                for (slot, value) in [(1, data), (2, origin), (3, last_event_id), (4, source)] {
                    extra.set(agent, slot, value)?;
                }
                extra.set(agent, 5, ports)?;
                Ok(Value::UNDEFINED)
            })
        })
    })
}

fn construct_close(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("CloseEvent constructor requires new");
    };
    let event_type = required_arg(agent, args, 0)?;
    let event_type = Value::string(coerce_string(agent, event_type)?);
    with_root(agent, event_type, |agent| {
        let options = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        let (flags, _) = state::init_options::<false>(agent, options)?;
        let empty = agent.string("")?;
        let extra = PrivateArray::new(
            agent,
            &[
                Value::number(CLOSE),
                Value::FALSE,
                Value::number(0.0),
                empty,
            ],
        )?;
        with_root(agent, extra.value(), |agent| {
            // CloseEventInit members in Web IDL order: code, reason, wasClean.
            if let Some(object) = options.as_object() {
                let code = option(agent, object, "code")?;
                if code != Value::UNDEFINED {
                    let code = to_unsigned_long(agent, code, IntegerConversion::Wrap)? & 0xffff;
                    extra.set(agent, 2, Value::number(f64::from(code)))?;
                }
                let reason = option(agent, object, "reason")?;
                if reason != Value::UNDEFINED {
                    let value = usv_string(agent, reason)?;
                    extra.set(agent, 3, value)?;
                }
                let clean = option(agent, object, "wasClean")?;
                let clean = agent.to_boolean(clean);
                extra.set(agent, 1, Value::boolean(clean))?;
            }
            let prototype = agent.host_prototype_from_new_target(CLOSE_EVENT, new_target)?;
            state::create(
                agent,
                prototype,
                event_type,
                flags,
                Value::NULL,
                extra.value(),
            )
        })
    })
}

fn close_field<const SLOT: u32>(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    fields(agent, this, CLOSE, CLOSE_EVENT)?.get(agent, SLOT)
}

/// A trusted `MessageEvent` (not bubbling, not cancelable) of type `kind`
/// for a native caller to fire: WebSocket messages, message ports and
/// `postMessage`. `ports` must be `MessagePort` objects and `source` the
/// source Window, a port or null; the caller keeps `data`, `source` and
/// `ports` alive until this returns.
pub(in crate::page) fn message_event(
    agent: &mut Agent,
    kind: &str,
    data: Value,
    origin: &str,
    ports: &[Value],
    source: Value,
) -> JsResult<Value> {
    let origin = agent.string(origin)?;
    with_root(agent, origin, |agent| {
        let ports = frozen_ports(agent, ports)?;
        with_root(agent, ports, |agent| {
            let empty = agent.string("")?;
            let extra = PrivateArray::new(
                agent,
                &[Value::number(MESSAGE), data, origin, empty, source, ports],
            )?;
            with_root(agent, extra.value(), |agent| {
                state::trusted_event(agent, MESSAGE_EVENT, kind, 0, Value::NULL, extra.value())
            })
        })
    })
}

/// A trusted `close` `CloseEvent` (not bubbling, not cancelable).
pub(in crate::page) fn close_event(
    agent: &mut Agent,
    clean: bool,
    code: u16,
    reason: &str,
) -> JsResult<Value> {
    let reason = agent.string(reason)?;
    with_root(agent, reason, |agent| {
        let extra = PrivateArray::new(
            agent,
            &[
                Value::number(CLOSE),
                Value::boolean(clean),
                Value::number(f64::from(code)),
                reason,
            ],
        )?;
        with_root(agent, extra.value(), |agent| {
            state::trusted_event(agent, CLOSE_EVENT, "close", 0, Value::NULL, extra.value())
        })
    })
}

/// An `unsigned long long` member: ToNumber, truncated and wrapped
/// modulo 2^64 (kept as a double).
fn unsigned_long_long(agent: &mut Agent, value: Value) -> JsResult<f64> {
    let number = agent.to_number(value)?;
    if !number.is_finite() {
        return Ok(0.0);
    }
    let modulus = 18_446_744_073_709_551_616.0_f64;
    let wrapped = number.trunc().rem_euclid(modulus);
    Ok(wrapped + 0.0)
}

fn construct_progress(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("ProgressEvent constructor requires new");
    };
    let event_type = required_arg(agent, args, 0)?;
    let event_type = Value::string(coerce_string(agent, event_type)?);
    with_root(agent, event_type, |agent| {
        let options = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        let (flags, _) = state::init_options::<false>(agent, options)?;
        let extra = PrivateArray::new(
            agent,
            &[
                Value::number(PROGRESS),
                Value::FALSE,
                Value::number(0.0),
                Value::number(0.0),
            ],
        )?;
        with_root(agent, extra.value(), |agent| {
            // ProgressEventInit members in Web IDL order.
            if let Some(object) = options.as_object() {
                let computable = option(agent, object, "lengthComputable")?;
                let computable = agent.to_boolean(computable);
                extra.set(agent, 1, Value::boolean(computable))?;
                for (slot, name) in [(2, "loaded"), (3, "total")] {
                    let value = option(agent, object, name)?;
                    if value != Value::UNDEFINED {
                        let number = unsigned_long_long(agent, value)?;
                        extra.set(agent, slot, Value::number(number))?;
                    }
                }
            }
            let prototype = agent.host_prototype_from_new_target(PROGRESS_EVENT, new_target)?;
            state::create(
                agent,
                prototype,
                event_type,
                flags,
                Value::NULL,
                extra.value(),
            )
        })
    })
}

fn progress_field<const SLOT: u32>(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    fields(agent, this, PROGRESS, PROGRESS_EVENT)?.get(agent, SLOT)
}

/// A trusted `ProgressEvent` (not bubbling, not cancelable).
pub(in crate::page) fn progress_event(
    agent: &mut Agent,
    kind: &str,
    computable: bool,
    loaded: f64,
    total: f64,
) -> JsResult<Value> {
    let extra = PrivateArray::new(
        agent,
        &[
            Value::number(PROGRESS),
            Value::boolean(computable),
            Value::number(loaded),
            Value::number(total),
        ],
    )?;
    with_root(agent, extra.value(), |agent| {
        state::trusted_event(agent, PROGRESS_EVENT, kind, 0, Value::NULL, extra.value())
    })
}

fn construct_page_transition(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("PageTransitionEvent constructor requires new");
    };
    let event_type = required_arg(agent, args, 0)?;
    let event_type = Value::string(coerce_string(agent, event_type)?);
    with_root(agent, event_type, |agent| {
        let options = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        let (flags, _) = state::init_options::<false>(agent, options)?;
        let persisted = match options.as_object() {
            Some(object) => {
                let value = option(agent, object, "persisted")?;
                agent.to_boolean(value)
            }
            None => false,
        };
        let extra = PrivateArray::new(
            agent,
            &[Value::number(PAGE_TRANSITION), Value::boolean(persisted)],
        )?;
        with_root(agent, extra.value(), |agent| {
            let prototype =
                agent.host_prototype_from_new_target(PAGE_TRANSITION_EVENT, new_target)?;
            state::create(
                agent,
                prototype,
                event_type,
                flags,
                Value::NULL,
                extra.value(),
            )
        })
    })
}

fn page_transition_field<const SLOT: u32>(
    agent: &mut Agent,
    this: Value,
    _: &[Value],
) -> JsResult<Value> {
    fields(agent, this, PAGE_TRANSITION, PAGE_TRANSITION_EVENT)?.get(agent, SLOT)
}

/// A trusted `pageshow` or `pagehide` `PageTransitionEvent` (not bubbling,
/// not cancelable; HTML "fire a page transition event").
pub(in crate::page) fn page_transition_event(
    agent: &mut Agent,
    kind: &str,
    persisted: bool,
) -> JsResult<Value> {
    let extra = PrivateArray::new(
        agent,
        &[Value::number(PAGE_TRANSITION), Value::boolean(persisted)],
    )?;
    with_root(agent, extra.value(), |agent| {
        state::trusted_event(
            agent,
            PAGE_TRANSITION_EVENT,
            kind,
            0,
            Value::NULL,
            extra.value(),
        )
    })
}
