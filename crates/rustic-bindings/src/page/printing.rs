//! `window.print()` (HTML §8.9.2 "Printing"): the page has no print
//! dialog of its own, so the printing steps fire `beforeprint`, then
//! `afterprint`, at the window. Printed output comes from `rustic print`
//! (layout.fragmentation), which lays the document out for print media.

use rustic_js::runtime::{Agent, JsResult, Value};

use super::events::define_method;

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    let window = agent.intrinsics.global;
    define_method(agent, window, "print", print, 0)
}

fn print(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    super::events::fire_at_window(agent, "beforeprint")?;
    super::events::fire_at_window(agent, "afterprint")?;
    Ok(Value::UNDEFINED)
}
