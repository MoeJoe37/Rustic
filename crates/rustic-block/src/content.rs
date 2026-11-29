//! Applying a cosmetic plan to a document (BLK-03): hiding rules and
//! procedural selectors in an isolated world, scriptlets in the page world.
//!
//! The isolated world shares the page's DOM but not its JavaScript
//! objects, so the page cannot see or tamper with the evaluator, and the
//! evaluator never runs page code. Scriptlets must run in the page world
//! (they change what page scripts see), so only packaged scriptlet sources
//! with JSON-encoded arguments are run there ([`crate::resources`]).

use rustic_base::Clock;
use rustic_devtools::json::Value;
use rustic_engine::{IsolatedWorld, ScriptStop, ScriptedDocument};

use crate::cosmetic::CosmeticPlan;
use crate::resources::scriptlet_program;

/// The content-world evaluator.
pub const COSMETIC_JS: &str = include_str!("../resources/cosmetic.js");
/// Heap for the cosmetic world.
pub const WORLD_HEAP_BYTES: usize = 8 * 1024 * 1024;
/// Steps one evaluation may take before it is stopped.
pub const STEP_BUDGET: u64 = 20_000_000;

/// Why a plan could not be applied.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContentError {
    /// The document stopped.
    Stopped(ScriptStop),
    /// The evaluator threw or ran out of steps (the message).
    Script(String),
}

impl std::fmt::Display for ContentError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stopped(stop) => write!(formatter, "document stopped: {stop:?}"),
            Self::Script(message) => write!(formatter, "cosmetic evaluator failed: {message}"),
        }
    }
}

impl std::error::Error for ContentError {}

/// The cosmetic world of one document.
pub struct CosmeticWorld {
    world: IsolatedWorld,
}

impl std::fmt::Debug for CosmeticWorld {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CosmeticWorld")
            .finish_non_exhaustive()
    }
}

/// The plan as the evaluator reads it.
pub fn plan_json(plan: &CosmeticPlan) -> String {
    let mut procedural: Vec<Value> = plan
        .html
        .iter()
        .map(|(_, selector)| {
            // HTML filters remove their matches.
            let mut selector = selector.clone();
            selector.action = crate::procedural::Action::Remove;
            selector.to_value()
        })
        .collect();
    procedural.extend(
        plan.procedural
            .iter()
            .map(|(_, selector)| selector.to_value()),
    );
    Value::object([
        ("css", Value::string(plan.css.as_str())),
        ("procedural", Value::Array(procedural)),
    ])
    .to_json()
}

fn run<C: Clock>(
    document: &mut ScriptedDocument<C>,
    world: &mut IsolatedWorld,
    source: &str,
) -> Result<String, ContentError> {
    document
        .run_in_world(world, |agent| {
            let previous = agent.step_budget();
            agent.set_step_budget(Some(STEP_BUDGET));
            let result = agent.evaluate(source).and_then(|value| {
                agent.run_jobs()?;
                Ok(value)
            });
            agent.set_step_budget(previous);
            match result {
                Ok(value) => Ok(agent.display(value)),
                Err(rustic_js::EvalError::Throw(value)) => Err(agent.describe_value(value)),
                Err(error) => Err(format!("{error:?}")),
            }
        })
        .map_err(ContentError::Stopped)?
        .map_err(ContentError::Script)
}

/// Apply the hiding rules, procedural selectors and HTML filters of `plan`
/// in a new isolated world; returns the world (for re-application) and
/// how many elements the procedural selectors matched.
pub fn apply_cosmetics<C: Clock>(
    document: &mut ScriptedDocument<C>,
    plan: &CosmeticPlan,
) -> Result<(CosmeticWorld, usize), ContentError> {
    apply_plan_json(document, &plan_json(plan))
}

fn apply_plan_json<C: Clock>(
    document: &mut ScriptedDocument<C>,
    plan: &str,
) -> Result<(CosmeticWorld, usize), ContentError> {
    let mut world = document
        .create_isolated_world(WORLD_HEAP_BYTES)
        .map_err(ContentError::Stopped)?;
    run(document, &mut world, COSMETIC_JS)?;
    let call = format!("__rusticBlockApply({})", Value::string(plan).to_json());
    let matched = run(document, &mut world, &call)?;
    Ok((CosmeticWorld { world }, matched.parse().unwrap_or(0)))
}

/// Run the procedural selectors again (after the page changed); returns how
/// many elements matched.
pub fn reapply<C: Clock>(
    document: &mut ScriptedDocument<C>,
    world: &mut CosmeticWorld,
) -> Result<usize, ContentError> {
    let matched = run(document, &mut world.world, "__rusticBlockApply(null)")?;
    Ok(matched.parse().unwrap_or(0))
}

/// Run `plan`'s scriptlets in the page world; returns the names that are
/// not packaged (skipped).
pub fn apply_scriptlets<C: Clock>(
    document: &mut ScriptedDocument<C>,
    plan: &CosmeticPlan,
) -> Result<Vec<String>, ContentError> {
    run_scriptlets(document, &plan.scriptlets)
}

fn run_scriptlets<C: Clock>(
    document: &mut ScriptedDocument<C>,
    calls: &[(String, Vec<String>)],
) -> Result<Vec<String>, ContentError> {
    if calls.is_empty() {
        return Ok(Vec::new());
    }
    let (source, unknown) = scriptlet_program(calls);
    let source = rustic_js::Source::from_str_limited(&source, rustic_js::MAX_SOURCE_UNITS)
        .map_err(|_| ContentError::Script("scriptlet program too long".to_owned()))?;
    document
        .run_host_script(&source)
        .map_err(ContentError::Stopped)?
        .map_err(ContentError::Script)?;
    Ok(unknown)
}

/// Most bytes of a transported plan.
pub const MAX_TRANSPORT_BYTES: usize = 4 * 1024 * 1024;

/// The plan as one JSON line, for handing it from the broker (which owns
/// the filters) to the renderer that runs the page.
pub fn transport_json(plan: &CosmeticPlan) -> String {
    let scriptlets = plan
        .scriptlets
        .iter()
        .map(|(name, args)| {
            let mut call = vec![Value::string(name.as_str())];
            call.extend(args.iter().map(|arg| Value::string(arg.as_str())));
            Value::Array(call)
        })
        .collect();
    Value::object([
        ("plan", Value::string(plan_json(plan))),
        ("scriptlets", Value::Array(scriptlets)),
    ])
    .to_json()
}

/// Apply a transported plan: scriptlets in the page world, then the
/// cosmetic plan in a new isolated world. The renderer treats the text as
/// data from the broker: scriptlet names must be packaged ones and the
/// plan only drives the packaged evaluator. Returns the world, if any.
pub fn apply_transport<C: Clock>(
    document: &mut ScriptedDocument<C>,
    text: &str,
) -> Result<Option<CosmeticWorld>, ContentError> {
    if text.len() > MAX_TRANSPORT_BYTES {
        return Err(ContentError::Script("cosmetic plan too large".to_owned()));
    }
    let malformed = || ContentError::Script("malformed cosmetic plan".to_owned());
    let value = Value::parse(text).map_err(|_| malformed())?;
    let plan = value
        .get("plan")
        .and_then(Value::as_str)
        .ok_or_else(malformed)?;
    let mut calls = Vec::new();
    for call in value
        .get("scriptlets")
        .and_then(Value::as_array)
        .ok_or_else(malformed)?
    {
        let parts: Option<Vec<String>> = call
            .as_array()
            .ok_or_else(malformed)?
            .iter()
            .map(|part| part.as_str().map(str::to_owned))
            .collect();
        let mut parts = parts.ok_or_else(malformed)?;
        if parts.is_empty() {
            return Err(malformed());
        }
        let name = parts.remove(0);
        calls.push((name, parts));
    }
    run_scriptlets(document, &calls)?;
    let empty = Value::parse(plan).ok().is_some_and(|plan| {
        plan.get("css").and_then(Value::as_str) == Some("")
            && plan
                .get("procedural")
                .and_then(Value::as_array)
                .is_some_and(<[Value]>::is_empty)
    });
    if empty {
        return Ok(None);
    }
    apply_plan_json(document, plan).map(|(world, _)| Some(world))
}
