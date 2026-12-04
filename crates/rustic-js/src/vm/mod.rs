//! JS-04: bytecode, the compiler from the syntax tree, and the
//! interpreter (ADR 0017).
//!
//! A script is parsed, compiled to register bytecode and then run; the
//! syntax tree is dropped after compilation. [`Agent::evaluate`] does all
//! three.

pub(crate) mod bytecode;
pub mod code_cache;
mod compile;
pub(crate) mod fast_path;
pub(crate) mod interp;
mod jit;
mod scope;

use std::collections::HashSet;
use std::fmt;

pub use bytecode::CodeId;
pub use code_cache::{CodeCache, CodeCacheLimits, CodeCacheStats};
pub use compile::CompileError;
pub(crate) use compile::{ModuleCode, compile_module};
pub use fast_path::FastPathStats;
pub use interp::VmLimits;
pub(crate) use interp::{LoopCollect, exponentiate};
pub use jit::{JitConfig, JitStats, JitTier};
pub(crate) use scope::DEFAULT_EXPORT;

use crate::ast::Program;
use crate::parser::{ParseError, ParseLimits, parse_eval, parse_script};
use crate::runtime::{Abrupt, Agent, JsResult, Value};
use crate::runtime::{EnvId, ErrorKind, StringId};
use crate::source::{MAX_SOURCE_UNITS, Source};

/// Why [`Agent::evaluate`] produced no value.
#[derive(Clone, Debug, PartialEq)]
pub enum EvalError {
    /// The source is longer than [`MAX_SOURCE_UNITS`].
    SourceTooLong,
    /// The source did not parse.
    Parse(ParseError),
    /// The script uses syntax the engine does not run yet, or is too
    /// large or too deeply nested to compile.
    Compile(CompileError),
    /// The script threw this value.
    Throw(Value),
    /// The heap budget ran out.
    OutOfMemory,
    /// The host cancelled the run.
    Cancelled,
}

impl fmt::Display for EvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EvalError::SourceTooLong => f.write_str("source too long"),
            EvalError::Parse(e) => e.fmt(f),
            EvalError::Compile(e) => write!(f, "{e:?}"),
            EvalError::Throw(_) => f.write_str("uncaught exception"),
            EvalError::OutOfMemory => f.write_str("out of memory"),
            EvalError::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for EvalError {}

impl From<Abrupt> for EvalError {
    fn from(abrupt: Abrupt) -> Self {
        match abrupt {
            Abrupt::Throw(value) => EvalError::Throw(value),
            Abrupt::OutOfMemory => EvalError::OutOfMemory,
            Abrupt::Cancelled => EvalError::Cancelled,
        }
    }
}

/// Bytes charged per source code unit for a script's parse tree while
/// it is compiled (TD-102). Measured peaks: about 10 for comment-heavy
/// Test262 files, 50 to 65 for dense minified code.
const AST_BYTES_PER_UNIT: usize = 32;

impl Agent {
    /// Charge the parse tree of `units` source code units to the heap
    /// budget; the caller releases the bytes once the tree is dropped.
    fn charge_parse(&mut self, units: usize) -> Result<usize, crate::runtime::OutOfMemory> {
        let bytes = units.saturating_mul(AST_BYTES_PER_UNIT);
        self.heap.charge_transient(bytes)?;
        Ok(bytes)
    }

    /// Compile a parsed script. The result is a heap record like any
    /// other: unless it is run or rooted it goes at the next collection.
    pub fn compile_script(&mut self, program: &Program) -> Result<CodeId, CompileError> {
        compile::compile_script(self, program)
    }

    /// Parse, compile and run `text` as a script, returning its completion
    /// value. The run collects garbage at its safe points, so handles the
    /// caller keeps across the call must be rooted ([`Agent::root`]).
    pub fn evaluate(&mut self, text: &str) -> Result<Value, EvalError> {
        let source = Source::from_str_limited(text, MAX_SOURCE_UNITS)
            .map_err(|_| EvalError::SourceTooLong)?;
        self.evaluate_source(&source)
    }

    /// Parse, compile and run script source with exact UTF-16 code units.
    /// As with [`Self::evaluate`], root any handles kept across this call.
    ///
    /// With a code cache attached ([`Self::set_code_cache`]) and no
    /// debugger, a source this agent's partition compiled before is
    /// instantiated from the cache instead of parsed and compiled again
    /// (PERF-12).
    pub fn evaluate_source(&mut self, source: &Source) -> Result<Value, EvalError> {
        let cache = if self.debug.is_none() {
            self.code_cache_handle()
        } else {
            None
        };
        let fast = self.fast_paths();
        if let Some(template) = cache.as_ref().and_then(|c| c.lookup(source.units(), fast)) {
            // Instantiating allocates but never collects, as compiling.
            let code = template
                .instantiate(&mut self.heap)
                .map_err(|_| EvalError::OutOfMemory)?;
            return Ok(self.run_script(code)?);
        }
        let mut limits = ParseLimits::default();
        if let Some(token) = self.cancellation() {
            limits.cancellation = token;
        }
        let charged = self
            .charge_parse(source.len())
            .map_err(|_| EvalError::OutOfMemory)?;
        let code = self.compile_source(source, &limits);
        self.heap.release_transient(charged);
        let code = code?;
        if let Some(cache) = &cache {
            cache.store(&self.heap, source.units(), fast, code);
        }
        Ok(self.run_script(code)?)
    }

    /// Parse and compile script source; the parse tree is dropped on return.
    fn compile_source(
        &mut self,
        source: &Source,
        limits: &ParseLimits,
    ) -> Result<CodeId, EvalError> {
        {
            let program = parse_script(source, limits).map_err(|e| match e {
                ParseError::Cancelled => EvalError::Cancelled,
                other => EvalError::Parse(other),
            })?;
            // With a debugger attached, the script gets an id and steps
            // (ADR 0072); the id is cleared again whatever compiling did.
            let script = if self.debug.is_some() {
                self.debug_register(source)
            } else {
                0
            };
            self.set_debug_compiling(script);
            let compiled = self.compile_script(&program);
            self.set_debug_compiling(0);
            compiled.map_err(EvalError::Compile)
        }
    }

    /// `CreateDynamicFunction` (§20.2.1.1.1) for ordinary and generator functions: the
    /// `Function` constructor. The parameters and body are parsed as one
    /// function expression in the global scope; text that closes the
    /// function early to smuggle in other code parses as something else
    /// and is a SyntaxError.
    /// `keyword` is `function` or `function*`.
    pub(crate) fn create_dynamic_function(
        &mut self,
        keyword: &str,
        params: &str,
        body: &str,
    ) -> JsResult<Value> {
        // The function is unnamed so that `anonymous` is not bound inside it;
        // its `name` is set afterwards.
        self.ensure_can_compile_strings()?;
        self.compile_function_text(keyword, params, body, "anonymous")
    }

    /// Compile an HTML event handler content attribute's body (HTML
    /// §8.1.8.1 "getting the current value of the event handler") as a
    /// function of `params` named `name`, in the global scope. Its policy
    /// is the host's (CSP `script-src-attr`), not the string-compilation
    /// switch that governs `eval` and `Function`.
    pub fn compile_event_handler(
        &mut self,
        params: &str,
        body: &str,
        name: &str,
    ) -> JsResult<Value> {
        self.compile_function_text("function", params, body, name)
    }

    fn compile_function_text(
        &mut self,
        keyword: &str,
        params: &str,
        body: &str,
        name: &str,
    ) -> JsResult<Value> {
        let text = format!("({keyword} ({params}\n) {{\n{body}\n}})");
        let syntax_error = |agent: &mut Agent, message: &str| {
            Err(agent.throw(crate::runtime::ErrorKind::SyntaxError, message))
        };
        let Ok(source) = Source::from_str_limited(&text, MAX_SOURCE_UNITS) else {
            return syntax_error(self, "function source too long");
        };
        let mut limits = ParseLimits::default();
        if let Some(token) = self.cancellation() {
            limits.cancellation = token;
        }
        let charged = self
            .charge_parse(source.len())
            .map_err(|_| Abrupt::OutOfMemory)?;
        let code = self.compile_dynamic_function(&source, &limits);
        self.heap.release_transient(charged);
        let f = self.run_script(code?)?;
        if let Some(o) = f.as_object() {
            let key = crate::runtime::PropertyKey::String(self.names.name);
            let name = self.string(name)?;
            self.define_property_or_throw(
                o,
                key,
                crate::runtime::PropertyDescriptor::data_with(name, false, false, true),
            )?;
        }
        Ok(f)
    }

    /// The parse and compile half of [`Self::create_dynamic_function`].
    fn compile_dynamic_function(
        &mut self,
        source: &Source,
        limits: &ParseLimits,
    ) -> JsResult<CodeId> {
        use crate::ast::{ExpressionKind, StatementKind};
        let syntax_error = |agent: &mut Agent, message: &str| {
            Err(agent.throw(crate::runtime::ErrorKind::SyntaxError, message))
        };
        let program = match parse_script(source, limits) {
            Ok(program) => program,
            Err(ParseError::Cancelled) => return Err(Abrupt::Cancelled),
            Err(e) => return syntax_error(self, &e.to_string()),
        };
        let single_function = match program.body.as_slice() {
            [statement] => match &statement.kind {
                StatementKind::Expression { expression, .. } => matches!(
                    &expression.kind,
                    ExpressionKind::Parenthesized(inner)
                        if matches!(inner.kind, ExpressionKind::Function(_))
                ),
                _ => false,
            },
            _ => false,
        };
        if !single_function {
            return syntax_error(self, "invalid function parameters or body");
        }
        match self.compile_script(&program) {
            Ok(code) => Ok(code),
            Err(CompileError::OutOfMemory) => Err(Abrupt::OutOfMemory),
            Err(e) => syntax_error(self, &format!("{e:?}")),
        }
    }

    /// PerformEval (§19.2.1.1) from its parse on: parse and compile the
    /// code, then EvalDeclarationInstantiation (§19.2.1.3). `env` is the
    /// caller's lexical environment; `var_hops` leads from it to the
    /// variable environment, or is `None` for the global environment.
    /// Returns the code to run on `env` with the caller's `this`.
    #[allow(clippy::too_many_arguments, reason = "the parts of one PerformEval")]
    pub(crate) fn prepare_eval(
        &mut self,
        text: StringId,
        env: EnvId,
        var_hops: Option<u16>,
        strict_caller: bool,
        in_function: bool,
        in_parameters: bool,
        forbid_arguments: bool,
    ) -> JsResult<CodeId> {
        self.ensure_can_compile_strings()?;
        self.heap.flatten(text)?;
        let units = self.heap.string(text).units().collect();
        let syntax_error =
            |agent: &mut Agent, message: &str| Err(agent.throw(ErrorKind::SyntaxError, message));
        let Ok(source) = Source::from_utf16(units, MAX_SOURCE_UNITS) else {
            return syntax_error(self, "eval source too long");
        };
        let mut limits = ParseLimits::default();
        if let Some(token) = self.cancellation() {
            limits.cancellation = token;
        }
        let charged = self
            .charge_parse(source.len())
            .map_err(|_| Abrupt::OutOfMemory)?;
        let result = self.prepare_eval_source(
            &source,
            &limits,
            env,
            var_hops,
            strict_caller,
            in_function,
            in_parameters,
            forbid_arguments,
        );
        self.heap.release_transient(charged);
        result
    }

    /// [`Self::prepare_eval`] from the parse on, while the parse tree is
    /// charged to the heap budget.
    #[allow(clippy::too_many_arguments, reason = "the parts of one PerformEval")]
    fn prepare_eval_source(
        &mut self,
        source: &Source,
        limits: &ParseLimits,
        env: EnvId,
        var_hops: Option<u16>,
        strict_caller: bool,
        in_function: bool,
        in_parameters: bool,
        forbid_arguments: bool,
    ) -> JsResult<CodeId> {
        let syntax_error =
            |agent: &mut Agent, message: &str| Err(agent.throw(ErrorKind::SyntaxError, message));
        let program = match parse_eval(source, limits, strict_caller, in_function) {
            Ok(program) => program,
            Err(ParseError::Cancelled) => return Err(Abrupt::Cancelled),
            Err(e) => return syntax_error(self, &e.to_string()),
        };
        if program.strict {
            // Strict eval code keeps its declarations to itself.
            return match compile::compile_eval(self, &program, var_hops, HashSet::new()) {
                Ok(code) => Ok(code),
                Err(CompileError::OutOfMemory) => Err(Abrupt::OutOfMemory),
                Err(e) => syntax_error(self, &format!("{e:?}")),
            };
        }
        let (function_names, var_names) = compile::eval_var_names(&program);
        // Eval code in a parameter list may not declare `arguments`
        // (§19.2.1.3 step 3.a: the parameters' environment would get it).
        if forbid_arguments
            && function_names
                .iter()
                .chain(&var_names)
                .any(|n| n == "arguments")
        {
            return syntax_error(self, "eval in a parameter list cannot declare `arguments`");
        }
        let annex_names = compile::eval_annex_b_names(&program);
        let functions = function_names.len();
        let mut names = Vec::new();
        for name in function_names.iter().chain(&var_names) {
            names.push(self.heap.intern_str(name)?);
        }
        // Nothing below collects garbage (this runs inside a native call
        // or an op), so the new code needs no root.
        let global = self.global_env;
        let var_env = match var_hops {
            Some(hops) => self.env_outer_n(env, hops),
            None => global,
        };
        // A var in a parameter default's eval may not redeclare a formal
        // parameter (§19.2.1.3 step 5.d).
        if in_parameters {
            for &name in &names {
                if self.has_non_deletable_binding(var_env, name) {
                    return syntax_error(
                        self,
                        "eval in a parameter list cannot redeclare a parameter",
                    );
                }
            }
        }
        // A var may not hoist past a lexical declaration of the same name
        // (step 3 for the global environment, step 4 for the rest).
        if var_env == global {
            for &name in &names {
                if self.has_lexical_declaration(global, name) {
                    return syntax_error(self, "redeclaration of a lexical binding by eval");
                }
            }
        }
        // Catch parameters are not lexical, so a var may share their name
        // (§B.3.4). A function's own top-level lexical declarations share
        // its variable environment here, so it is checked too.
        let mut at = env;
        loop {
            for &name in &names {
                if self.has_lexical_binding(at, name) {
                    return syntax_error(self, "redeclaration of a lexical binding by eval");
                }
            }
            if at == var_env {
                break;
            }
            match self.outer_environment(at) {
                Some(outer) => at = outer,
                None => break,
            }
        }
        if var_env == global {
            let object = self.intrinsics.global;
            for &name in &names[..functions] {
                if !self.can_declare_global_function(object, name)? {
                    return Err(self.throw(
                        ErrorKind::TypeError,
                        "cannot redefine a global property as a function",
                    ));
                }
            }
            for &name in &names[functions..] {
                if !self.can_declare_global_var(object, name)? {
                    return Err(self.throw(
                        ErrorKind::TypeError,
                        "cannot declare a global variable on a non-extensible global object",
                    ));
                }
            }
        }
        // §B.3.2.3: a block-level function also becomes a var unless a
        // binding of its name sits between the code and the variable
        // environment, or the global environment cannot take it.
        let mut annex = Vec::new();
        for text in annex_names {
            let name = self.heap.intern_str(&text)?;
            let mut exists = false;
            let mut at = env;
            while at != var_env {
                if self.is_declarative_environment(at) && self.has_binding(at, name)? {
                    exists = true;
                    break;
                }
                match self.outer_environment(at) {
                    Some(outer) => at = outer,
                    None => break,
                }
            }
            let definable = !exists
                && (var_env != global
                    || (!self.has_lexical_declaration(global, name)
                        && self.can_declare_global_var(self.intrinsics.global, name)?));
            if definable {
                annex.push((text, name));
            }
        }
        let approved = annex.iter().map(|(text, _)| text.clone()).collect();
        let code = match compile::compile_eval(self, &program, var_hops, approved) {
            Ok(code) => code,
            Err(CompileError::OutOfMemory) => return Err(Abrupt::OutOfMemory),
            Err(e) => return syntax_error(self, &format!("{e:?}")),
        };
        drop(program);
        let annex: Vec<StringId> = annex
            .into_iter()
            .map(|(_, name)| name)
            .filter(|name| !names.contains(name))
            .collect();
        if var_env == global {
            for &name in annex.iter().chain(&names) {
                self.create_global_var_binding(global, name, true)?;
            }
        } else {
            for &name in annex.iter().chain(&names) {
                if !self.has_binding(var_env, name)? {
                    self.create_mutable_binding(var_env, name, true)?;
                    self.initialize_binding(var_env, name, Value::UNDEFINED)?;
                }
            }
        }
        Ok(code)
    }

    /// `eval(x)` called indirectly (§19.2.1.1 with `direct` false): global
    /// code with the global `this`.
    pub(crate) fn indirect_eval(&mut self, x: Value) -> JsResult<Value> {
        let Some(text) = x.as_string() else {
            return Ok(x);
        };
        let env = self.global_env;
        let code = self.prepare_eval(text, env, None, false, false, false, false)?;
        self.run_eval(code, env)
    }
}
