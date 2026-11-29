//! `MediaQueryListEvent` (CSSOM View §4.2) and firing `change` at a
//! `MediaQueryList`. The event's fields live in the record's extra slot as
//! `[media, matches]`.

use rustic_js::runtime::{Agent, JsResult, Value};

use crate::webidl::{DomStringConversion, coerce_string, from_dom_string, to_dom_string};

use super::super::{install_interface, required_arg};
use super::state::{self, Event};
use super::{PrivateArray, fire_at_object, option, with_root};

pub(in crate::page) const MEDIA_EVENT: &str = "MediaQueryListEvent";

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        MEDIA_EVENT,
        Some("Event"),
        construct,
        1,
        &[
            ("media", "get media", field::<0>),
            ("matches", "get matches", field::<1>),
        ],
        |_, _| Ok(()),
    )
}

fn construct(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("MediaQueryListEvent requires new");
    };
    let event_type = required_arg(agent, args, 0)?;
    let event_type = Value::string(coerce_string(agent, event_type)?);
    with_root(agent, event_type, |agent| {
        let options = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        let (flags, _) = state::init_options::<false>(agent, options)?;
        let mut fields = [agent.string("")?, Value::FALSE];
        if let Some(object) = options.as_object() {
            let media = option(agent, object, "media")?;
            if media != Value::UNDEFINED {
                let text = to_dom_string(agent, media, DomStringConversion::Default)?;
                fields[0] = from_dom_string(agent, &text)?;
            }
            let matches = option(agent, object, "matches")?;
            fields[1] = Value::boolean(agent.to_boolean(matches));
        }
        let extra = PrivateArray::new(agent, &fields)?;
        with_root(agent, extra.value(), |agent| {
            let prototype = agent.host_prototype_from_new_target(MEDIA_EVENT, new_target)?;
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

fn field<const SLOT: u32>(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let event = Event::receiver(agent, this)?;
    let extra = event.extra_value(agent)?;
    match PrivateArray::from_value(extra) {
        Some(fields) => fields.get(agent, SLOT),
        None => agent.type_error("expected a MediaQueryListEvent receiver"),
    }
}

/// Fire a trusted `change` `MediaQueryListEvent` at `target`.
pub(in crate::page) fn fire_media_change(
    agent: &mut Agent,
    target: Value,
    media: &str,
    matches: bool,
) -> JsResult<()> {
    let media = agent.string(media)?;
    let extra = PrivateArray::new(agent, &[media, Value::boolean(matches)])?;
    let event = with_root(agent, extra.value(), |agent| {
        state::trusted_event(agent, MEDIA_EVENT, "change", 0, Value::NULL, extra.value())
    })?;
    fire_at_object(agent, target, event).map(|_| ())
}
