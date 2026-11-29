//! Applying a cosmetic plan to a document (BLK-03): hiding rules and
//! procedural selectors in an isolated world, scriptlets in the page world.
//!
//! The isolated world shares the page's DOM but not its JavaScript
//! objects, so the page cannot see or tamper with the evaluator, and the
//! evaluator never runs page code. Scriptlets must run in the page world
//! (they change what page scripts see), so only packaged scriptlet sources
//! with JSON-encoded arguments are run there ([`crate::resources`]).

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

fn run(
    document: &mut ScriptedDocument,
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
pub fn apply_cosmetics(
    document: &mut ScriptedDocument,
    plan: &CosmeticPlan,
) -> Result<(CosmeticWorld, usize), ContentError> {
    let mut world = document
        .create_isolated_world(WORLD_HEAP_BYTES)
        .map_err(ContentError::Stopped)?;
    run(document, &mut world, COSMETIC_JS)?;
    let call = format!(
        "__rusticBlockApply({})",
        Value::string(plan_json(plan)).to_json()
    );
    let matched = run(document, &mut world, &call)?;
    Ok((CosmeticWorld { world }, matched.parse().unwrap_or(0)))
}

/// Run the procedural selectors again (after the page changed); returns how
/// many elements matched.
pub fn reapply(
    document: &mut ScriptedDocument,
    world: &mut CosmeticWorld,
) -> Result<usize, ContentError> {
    let matched = run(document, &mut world.world, "__rusticBlockApply(null)")?;
    Ok(matched.parse().unwrap_or(0))
}

/// Run `plan`'s scriptlets in the page world; returns the names that are
/// not packaged (skipped).
pub fn apply_scriptlets(
    document: &mut ScriptedDocument,
    plan: &CosmeticPlan,
) -> Result<Vec<String>, ContentError> {
    if plan.scriptlets.is_empty() {
        return Ok(Vec::new());
    }
    let (source, unknown) = scriptlet_program(&plan.scriptlets);
    let source = rustic_js::Source::from_str_limited(&source, rustic_js::MAX_SOURCE_UNITS)
        .map_err(|_| ContentError::Script("scriptlet program too long".to_owned()))?;
    document
        .run_host_script(&source)
        .map_err(ContentError::Stopped)?
        .map_err(ContentError::Script)?;
    Ok(unknown)
}
