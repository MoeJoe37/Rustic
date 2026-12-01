//! Procedural cosmetic selectors (BLK-03): `div:has-text(/ad/i):upward(2)`
//! and friends, parsed into a bounded plan of steps that the content-world
//! evaluator ([`crate::content`]) runs.
//!
//! Parsing validates everything a list controls: the step count, nesting
//! depth, every regular expression (with the engine's own parser) and every
//! `:style()` declaration (no `url()`, escapes or braces), so the evaluator
//! only ever sees plans this module produced.

use rustic_devtools::json::Value;

use crate::filter::{FilterError, MAX_REGEX_BYTES};

/// Most steps in one selector (nested plans included).
pub const MAX_STEPS: usize = 16;
/// Deepest nesting of `:has()`/`:not()`/`:if()` plans.
pub const MAX_DEPTH: usize = 4;
/// Most generations `:upward(n)` may climb.
pub const MAX_UPWARD: u32 = 256;

/// A text argument: a substring or a regular expression.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TextMatch {
    /// Contains this text.
    Text(String),
    /// Matches this expression (source, flags).
    Regex(String, String),
}

impl TextMatch {
    fn parse(text: &str) -> Result<Self, FilterError> {
        let text = unquote(text.trim());
        if let Some(body) = text.strip_prefix('/') {
            if let Some((source, flags)) = body.rsplit_once('/') {
                if !source.is_empty() && flags.chars().all(|c| matches!(c, 'i' | 'm' | 's' | 'u')) {
                    if source.len() > MAX_REGEX_BYTES {
                        return Err(FilterError::BadRegex);
                    }
                    let units: Vec<u16> = source.encode_utf16().collect();
                    let parsed_flags = rustic_js::regexp::Flags {
                        ignore_case: flags.contains('i'),
                        multiline: flags.contains('m'),
                        dot_all: flags.contains('s'),
                        unicode: flags.contains('u'),
                        ..Default::default()
                    };
                    rustic_js::regexp::Regex::validate(&units, parsed_flags)
                        .map_err(|_| FilterError::BadRegex)?;
                    return Ok(Self::Regex(source.to_owned(), flags.to_owned()));
                }
            }
        }
        Ok(Self::Text(text.to_owned()))
    }

    fn to_value(&self) -> Value {
        match self {
            Self::Text(text) => Value::object([("text", Value::string(text.as_str()))]),
            Self::Regex(source, flags) => Value::object([
                ("re", Value::string(source.as_str())),
                ("flags", Value::string(flags.as_str())),
            ]),
        }
    }
}

fn unquote(text: &str) -> &str {
    for quote in ['"', '\''] {
        if text.len() >= 2 && text.starts_with(quote) && text.ends_with(quote) {
            return &text[1..text.len() - 1];
        }
    }
    text
}

/// One step of a plan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Step {
    /// A CSS selector: from the document at the start, relative to each
    /// current element later (it then starts with a combinator or is a
    /// descendant selector).
    Css(String),
    /// Text content matches.
    HasText(TextMatch),
    /// An attribute whose name (and value) match.
    MatchesAttr(TextMatch, Option<TextMatch>),
    /// A computed style property matches (`pseudo`: `::before`/`::after`).
    MatchesCss {
        /// The pseudo-element, if any.
        pseudo: Option<String>,
        /// The property.
        name: String,
        /// The expected value.
        value: TextMatch,
    },
    /// The page's media matches this query.
    MatchesMedia(String),
    /// The document's path and query match.
    MatchesPath(TextMatch),
    /// Text content at least this long.
    MinTextLength(u32),
    /// The nth ancestor.
    UpwardBy(u32),
    /// The nearest ancestor matching a selector.
    UpwardTo(String),
    /// Some descendant matches the plan (`:has`, `:if`, `:-abp-has`).
    Has(Vec<Step>),
    /// No descendant matches the plan, or (for a plain selector) the element
    /// does not match (`:not`, `:if-not`).
    Not(Vec<Step>),
    /// Every element except the matches and their ancestors/descendants.
    Others,
    /// Re-run when these attributes change.
    WatchAttr(Vec<String>),
}

/// What happens to the matches.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Action {
    /// Hide them.
    Hide,
    /// Remove them from the tree.
    Remove,
    /// Apply these declarations.
    Style(String),
    /// Remove matching attributes.
    RemoveAttr(TextMatch),
    /// Remove matching classes.
    RemoveClass(TextMatch),
}

/// A parsed procedural selector.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProceduralSelector {
    /// The steps, starting with a CSS step.
    pub steps: Vec<Step>,
    /// The action.
    pub action: Action,
}

impl ProceduralSelector {
    /// Parse a selector (procedural or plain with an action).
    pub fn parse(selector: &str) -> Result<Self, FilterError> {
        let mut budget = MAX_STEPS;
        let (steps, action) = parse_steps(selector, 0, &mut budget, true)?;
        match steps.first() {
            Some(Step::Css(_)) => {}
            _ => return Err(FilterError::BadSelector),
        }
        Ok(Self {
            steps,
            action: action.unwrap_or(Action::Hide),
        })
    }

    /// A plain CSS rule for it, when it needs no evaluator (one CSS step
    /// with a hide or style action).
    pub fn as_css(&self) -> Option<String> {
        let [Step::Css(selector)] = self.steps.as_slice() else {
            return None;
        };
        match &self.action {
            Action::Hide => Some(format!("{selector}{{display:none!important}}")),
            Action::Style(declarations) => Some(format!("{selector}{{{declarations}}}")),
            _ => None,
        }
    }

    /// The plan as JSON for the evaluator.
    pub fn to_value(&self) -> Value {
        let action = match &self.action {
            Action::Hide => Value::object([("op", Value::string("hide"))]),
            Action::Remove => Value::object([("op", Value::string("remove"))]),
            Action::Style(declarations) => Value::object([
                ("op", Value::string("style")),
                ("arg", Value::string(declarations.as_str())),
            ]),
            Action::RemoveAttr(text) => Value::object([
                ("op", Value::string("remove-attr")),
                ("arg", text.to_value()),
            ]),
            Action::RemoveClass(text) => Value::object([
                ("op", Value::string("remove-class")),
                ("arg", text.to_value()),
            ]),
        };
        Value::object([("steps", steps_value(&self.steps)), ("action", action)])
    }
}

fn steps_value(steps: &[Step]) -> Value {
    Value::Array(steps.iter().map(step_value).collect())
}

fn step_value(step: &Step) -> Value {
    let op = |name: &str, arg: Value| Value::object([("op", Value::string(name)), ("arg", arg)]);
    match step {
        Step::Css(selector) => op("css", Value::string(selector.as_str())),
        Step::HasText(text) => op("has-text", text.to_value()),
        Step::MatchesAttr(name, value) => op(
            "matches-attr",
            Value::object([
                ("name", name.to_value()),
                (
                    "value",
                    value.as_ref().map_or(Value::Null, TextMatch::to_value),
                ),
            ]),
        ),
        Step::MatchesCss {
            pseudo,
            name,
            value,
        } => op(
            "matches-css",
            Value::object([
                (
                    "pseudo",
                    pseudo
                        .as_ref()
                        .map_or(Value::Null, |p| Value::string(p.as_str())),
                ),
                ("name", Value::string(name.as_str())),
                ("value", value.to_value()),
            ]),
        ),
        Step::MatchesMedia(query) => op("matches-media", Value::string(query.as_str())),
        Step::MatchesPath(text) => op("matches-path", text.to_value()),
        Step::MinTextLength(length) => op("min-text-length", Value::int(*length)),
        Step::UpwardBy(count) => op("upward", Value::int(*count)),
        Step::UpwardTo(selector) => op("upward-to", Value::string(selector.as_str())),
        Step::Has(steps) => op("has", steps_value(steps)),
        Step::Not(steps) => op("not", steps_value(steps)),
        Step::Others => op("others", Value::Null),
        Step::WatchAttr(names) => op(
            "watch-attr",
            Value::Array(names.iter().map(|n| Value::string(n.as_str())).collect()),
        ),
    }
}

/// Known operators, longest first so prefixes do not shadow them.
const OPERATORS: &[&str] = &[
    "matches-css-before",
    "matches-css-after",
    "-abp-contains",
    "min-text-length",
    "matches-media",
    "matches-attr",
    "matches-path",
    "remove-class",
    "matches-css",
    "remove-attr",
    "watch-attr",
    "has-text",
    "-abp-has",
    "if-not",
    "others",
    "remove",
    "shadow",
    "upward",
    "xpath",
    "spath",
    "style",
    "has",
    "not",
    "if",
];

/// Find the next `:operator(` at depth 0 from `from`; returns the colon's
/// index, the operator and the argument's byte range.
fn next_operator(
    text: &str,
    from: usize,
) -> Result<Option<(usize, &'static str, usize, usize)>, FilterError> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut index = from;
    while index < bytes.len() {
        let byte = bytes[index];
        match (quote, byte) {
            (_, b'\\') => {
                index += 2;
                continue;
            }
            (Some(q), b) if b == q => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(byte),
            (None, b'(' | b'[') => depth += 1,
            (None, b')' | b']') => depth -= 1,
            (None, b':') if depth == 0 => {
                let rest = &text[index + 1..];
                if let Some(operator) = OPERATORS
                    .iter()
                    .find(|op| rest.starts_with(**op) && rest[op.len()..].starts_with('('))
                {
                    let open = index + 1 + operator.len();
                    let close = matching_paren(text, open)?;
                    return Ok(Some((index, operator, open + 1, close)));
                }
            }
            _ => {}
        }
        index += 1;
    }
    Ok(None)
}

fn matching_paren(text: &str, open: usize) -> Result<usize, FilterError> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut index = open;
    // A regex argument may contain unbalanced parentheses inside `/…/`;
    // uBO's syntax requires them escaped, so `\(` is skipped.
    while index < bytes.len() {
        let byte = bytes[index];
        match (quote, byte) {
            (_, b'\\') => {
                index += 2;
                continue;
            }
            (Some(q), b) if b == q => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(byte),
            (None, b'(') => depth += 1,
            (None, b')') => {
                depth -= 1;
                if depth == 0 {
                    return Ok(index);
                }
            }
            _ => {}
        }
        index += 1;
    }
    Err(FilterError::BadSelector)
}

fn contains_procedural(text: &str) -> Result<bool, FilterError> {
    let mut from = 0;
    while let Some((colon, operator, _, close)) = next_operator(text, from)? {
        let _ = colon;
        if !matches!(operator, "not" | "has") {
            return Ok(true);
        }
        from = close + 1;
    }
    // Nested inside :not()/:has() arguments.
    let mut from = 0;
    while let Some((_, _, open, close)) = next_operator(text, from)? {
        if contains_procedural(&text[open..close])? {
            return Ok(true);
        }
        from = close + 1;
    }
    Ok(false)
}

fn spend(budget: &mut usize) -> Result<(), FilterError> {
    *budget = budget.checked_sub(1).ok_or(FilterError::BadSelector)?;
    Ok(())
}

fn check_css(selector: &str) -> Result<String, FilterError> {
    let selector = selector.trim();
    if selector.is_empty() || selector.contains(['{', '}']) {
        return Err(FilterError::BadSelector);
    }
    Ok(selector.to_owned())
}

fn check_style(declarations: &str) -> Result<String, FilterError> {
    let declarations = declarations.trim();
    let lower = declarations.to_ascii_lowercase();
    if declarations.is_empty()
        || declarations.contains(['{', '}', '\\', '<'])
        || lower.contains("url(")
        || lower.contains("image-set(")
        || lower.contains("expression(")
        || lower.contains("@import")
    {
        return Err(FilterError::BadSelector);
    }
    Ok(declarations.to_owned())
}

/// Parse `text` into steps; `top`: whether an action may end it.
fn parse_steps(
    text: &str,
    depth: usize,
    budget: &mut usize,
    top: bool,
) -> Result<(Vec<Step>, Option<Action>), FilterError> {
    if depth > MAX_DEPTH {
        return Err(FilterError::BadSelector);
    }
    let mut steps = Vec::new();
    let mut action = None;
    let mut css = String::new();
    let mut from = 0;
    let flush =
        |css: &mut String, steps: &mut Vec<Step>, budget: &mut usize| -> Result<(), FilterError> {
            if !css.trim().is_empty() {
                spend(budget)?;
                steps.push(Step::Css(check_css(css)?));
            }
            css.clear();
            Ok(())
        };
    while let Some((colon, operator, open, close)) = next_operator(text, from)? {
        css.push_str(&text[from..colon]);
        let argument = &text[open..close];
        from = close + 1;
        if action.is_some() {
            // Nothing may follow an action.
            return Err(FilterError::BadSelector);
        }
        // `:not()`/`:has()` with only CSS inside stay CSS.
        if matches!(operator, "not" | "has") && !contains_procedural(argument)? {
            css.push_str(&text[colon..=close]);
            continue;
        }
        flush(&mut css, &mut steps, budget)?;
        if steps.is_empty()
            && !matches!(
                operator,
                "remove" | "style" | "remove-attr" | "remove-class"
            )
        {
            // A leading operator applies to every element.
            spend(budget)?;
            steps.push(Step::Css("*".to_owned()));
        }
        let step = match operator {
            "has-text" | "-abp-contains" => Step::HasText(TextMatch::parse(argument)?),
            "matches-attr" => {
                let (name, value) = split_attr(argument);
                Step::MatchesAttr(
                    TextMatch::parse(name)?,
                    value.map(TextMatch::parse).transpose()?,
                )
            }
            "matches-css" | "matches-css-before" | "matches-css-after" => {
                let (name, value) = argument.split_once(':').ok_or(FilterError::BadSelector)?;
                let pseudo = match operator {
                    "matches-css-before" => Some("::before".to_owned()),
                    "matches-css-after" => Some("::after".to_owned()),
                    _ => None,
                };
                Step::MatchesCss {
                    pseudo,
                    name: name.trim().to_ascii_lowercase(),
                    value: TextMatch::parse(value)?,
                }
            }
            "matches-media" => Step::MatchesMedia(argument.trim().to_owned()),
            "matches-path" => Step::MatchesPath(TextMatch::parse(argument)?),
            "min-text-length" => Step::MinTextLength(
                argument
                    .trim()
                    .parse()
                    .map_err(|_| FilterError::BadSelector)?,
            ),
            "upward" => {
                let argument = argument.trim();
                match argument.parse::<u32>() {
                    Ok(count) if (1..=MAX_UPWARD).contains(&count) => Step::UpwardBy(count),
                    Ok(_) => return Err(FilterError::BadSelector),
                    Err(_) => Step::UpwardTo(check_css(argument)?),
                }
            }
            "has" | "-abp-has" | "if" => {
                let (nested, nested_action) = parse_steps(argument, depth + 1, budget, false)?;
                if nested_action.is_some() || nested.is_empty() {
                    return Err(FilterError::BadSelector);
                }
                Step::Has(nested)
            }
            "not" | "if-not" => {
                let (nested, nested_action) = parse_steps(argument, depth + 1, budget, false)?;
                if nested_action.is_some() || nested.is_empty() {
                    return Err(FilterError::BadSelector);
                }
                Step::Not(nested)
            }
            "others" => Step::Others,
            "spath" => Step::Css(check_css(argument)?),
            "watch-attr" => Step::WatchAttr(
                argument
                    .split(',')
                    .map(|name| name.trim().to_ascii_lowercase())
                    .filter(|name| !name.is_empty())
                    .collect(),
            ),
            "remove" | "style" | "remove-attr" | "remove-class" if top => {
                action = Some(match operator {
                    "remove" if argument.trim().is_empty() => Action::Remove,
                    "style" => Action::Style(check_style(argument)?),
                    "remove-attr" => Action::RemoveAttr(TextMatch::parse(argument)?),
                    "remove-class" => Action::RemoveClass(TextMatch::parse(argument)?),
                    _ => return Err(FilterError::BadSelector),
                });
                continue;
            }
            // `:xpath()` and `:shadow()` are inventoried as not ported.
            _ => return Err(FilterError::BadSelector),
        };
        spend(budget)?;
        steps.push(step);
    }
    css.push_str(&text[from..]);
    if action.is_some() && !css.trim().is_empty() {
        return Err(FilterError::BadSelector);
    }
    flush(&mut css, &mut steps, budget)?;
    Ok((steps, action))
}

fn split_attr(argument: &str) -> (&str, Option<&str>) {
    // `name="value"`, `"/re/"="/re/"`: split at the `=` outside quotes and
    // regex slashes.
    let bytes = argument.as_bytes();
    let mut quote: Option<u8> = None;
    for (index, &byte) in bytes.iter().enumerate() {
        match (quote, byte) {
            (Some(q), b) if b == q => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(byte),
            (None, b'=') => return (&argument[..index], Some(&argument[index + 1..])),
            _ => {}
        }
    }
    (argument, None)
}
