//! The bytecode interpreter (JS-04).
//!
//! Frames live in the agent ([`VmState`]): registers on one value stack,
//! call records on another. A call from script to script pushes a frame
//! and keeps running the same Rust loop, so script recursion never grows
//! the Rust stack; only a call through native code (a getter, a
//! conversion method, a built-in that calls back) nests a Rust frame, and
//! that nesting is bounded.
//!
//! Collection happens only at safe points of a run the host started
//! (loop back edges and calls), where every live value is in a register,
//! a frame or an environment. Runs nested inside native code never
//! collect, because that code holds handles in Rust locals.

use std::rc::Rc;

use rustic_base::CancellationToken;

use super::bytecode::{
    BinOp, CacheKind, CallCache, CallCacheKind, CodeId, FunctionCode, FunctionKind, MAX_DEOPTS,
    NamedSite, Op, POLY_BYTES, POLY_ENTRIES, Reg, SiteCache, UNMAPPED_PARAMETER, UnOp, declare,
};
use super::compile::{EVAL_GLOBAL_VARS, EVAL_PARAM_ARGS, EVAL_PARAMETERS};
use super::fast_path::{self, FastPathStats};
use crate::runtime::{
    Abrupt, Agent, BINDING_IMPORT, BINDING_MUTABLE, BINDING_STRICT, BigIntBinary, BigIntUnary,
    Class, EnvId, ErrorKind, FLAG_EXTENSIBLE, FLAG_PROTOTYPE, Generator, GeneratorState, Internal,
    Job, JsResult, JsStr, Kind, NativeFn, ObjectId, PropertyDescriptor, PropertyKey, Reference,
    ReferenceBase, SameNumeric, ShapeId, StringId, Tracer, Value, iterator_result,
    same_numeric_types,
};

/// Bounds on what running script may use beyond the heap.
#[derive(Clone, Copy, Debug)]
pub struct VmLimits {
    /// Most call frames. A deeper call throws a RangeError.
    pub max_frames: usize,
    /// Most values on the register stack (8 bytes each). A call that
    /// would exceed it throws a RangeError.
    pub max_stack_values: usize,
    /// Most script runs nested through native code (getters, conversion
    /// methods, callbacks). These nest Rust frames, so the bound is small.
    pub max_native_depth: u32,
    /// Most bytes of Rust stack nested runs may use beyond the outermost
    /// one. Unoptimized builds use far more stack per level, so this is
    /// what keeps [`Self::max_native_depth`] safe in both.
    pub max_native_stack_bytes: usize,
}

impl Default for VmLimits {
    fn default() -> Self {
        Self {
            max_frames: 10_000,
            max_stack_values: 1 << 20,
            max_native_depth: 96,
            max_native_stack_bytes: 1024 * 1024,
        }
    }
}

/// One activation of a compiled function.
#[derive(Debug)]
struct Frame {
    code: Rc<FunctionCode>,
    code_id: CodeId,
    /// The next op to run.
    pc: u32,
    /// Where the frame's registers start on the value stack.
    base: u32,
    /// Where to cut the value stack when the frame returns (below its
    /// registers, and below its arguments when the host pushed them).
    floor: u32,
    /// The actual arguments, wherever the caller left them.
    args_at: u32,
    argc: u32,
    /// The running lexical environment.
    env: EnvId,
    /// Environments this frame has pushed.
    depth: u16,
    /// The caller's register for the result.
    ret: Reg,
    /// A `new` call: a non-object result is replaced by `this`.
    construct: bool,
    this: Value,
    /// The function object, or undefined for a script.
    function: Value,
    new_target: Value,
    /// The generator object whose body this frame runs, or undefined.
    generator: Value,
    /// The frame was resumed from a generator object (it is the first
    /// frame of its run), so a `yield` or `await` ends that run.
    resumed: bool,
    /// The realm the frame's code runs in: its function's, or for a
    /// script, module or eval the realm that started it.
    realm: u16,
    /// The realm that was running when the frame was pushed.
    caller_realm: u16,
}

/// The interpreter's state in an agent.
#[derive(Debug, Default)]
pub(crate) struct VmState {
    pub(super) stack: Vec<Value>,
    /// Environments, namespaces and code of graphs currently being evaluated.
    pub(crate) modules: Vec<crate::module::ModuleInstance>,
    pub(crate) import_loader: crate::module::ImportLoader,
    frames: Vec<Frame>,
    /// Native calls and nested runs in progress.
    native_depth: u32,
    /// How many proxy internal methods are running inside each other.
    pub(crate) proxy_depth: u32,
    /// The `native_depth` at which collection may run: zero, or the depth
    /// of a generator body resumed by a generator method that script
    /// called directly (see [`Agent::generator_resume`]).
    collect_floor: u32,
    /// Set just before a call from a site that holds no unrooted values
    /// on the Rust stack (a bytecode call, an iterator step, a `yield*`
    /// step, a host call); `call_native` moves it to `native_from_safe_site`.
    safe_site: bool,
    /// The running native function was called from such a site.
    native_from_safe_site: bool,
    cancel: Option<CancellationToken>,
    /// Bumped when a global lexical binding is created, which can shadow
    /// a property of the global object that a site has cached.
    lexical_generation: u32,
    limits: VmLimits,
    /// Where the Rust stack was when the outermost run started.
    stack_base: usize,
    /// Safe points left before the run is cancelled, if budgeted.
    steps_left: Option<u64>,
    /// When set, every cache epoch is unique, so no site ever hits.
    caches_off: Option<std::cell::Cell<u32>>,
    /// The PERF-02 fast paths (quickening, superinstructions, polymorphic
    /// property caches, megamorphic property cache, call caches) are off:
    /// the reference path.
    fast_paths_off: bool,
    /// Counts of fast-path rewrites.
    fast_path_stats: FastPathStats,
    /// Lazily allocated global megamorphic property stub cache (keyed by
    /// shape, prototype, and interned property name; validated by epoch).
    mega_cache: Option<Box<[MegaEntry; MEGA_CACHE_SIZE]>>,
    /// The embedder's script code cache and this agent's partition of it.
    code_cache: Option<super::code_cache::CodeCacheHandle>,
    /// `NewTarget` of the running native function: `None` when it was
    /// called rather than constructed.
    native_new_target: Option<ObjectId>,
    /// The running native function object (the active function).
    native_function: Option<ObjectId>,
    /// Arrays whose `join` is running, for cycle detection. Natives are
    /// on the stack while these are set, so no collection sees them.
    pub(crate) join_stack: Vec<ObjectId>,
    /// `Math.random` state (xorshift64*); zero until first seeded.
    pub(crate) random_state: u64,
    /// A fixed current time for `Date`, or `None` for the system clock.
    pub(crate) clock: Option<f64>,
    /// Local time minus UTC, in milliseconds.
    pub(crate) time_zone_offset_ms: f64,
    /// Set by a `yield` that ended a run, as opposed to a `return`.
    yielded: bool,
    /// Promise jobs waiting to run (§9.5), oldest first.
    pub(crate) jobs: std::collections::VecDeque<Job>,
    /// The job [`Agent::run_jobs`] is running, kept here so its values
    /// stay rooted.
    pub(crate) running_job: Option<Job>,
    /// Rejection tracker calls the host has not taken yet (§27.2.1.9).
    pub(crate) rejections: Vec<crate::runtime::RejectionEvent>,
    /// Whether `Atomics.wait` may block this agent (`AgentCanSuspend`).
    pub(crate) can_block: bool,
    /// `Atomics.waitAsync` promises that have not settled, oldest first.
    pub(crate) waiters: Vec<crate::runtime::Waiter>,
    /// Values kept alive until the end of the current job turn by
    /// `WeakRef.prototype.deref` (`[[KeptAlive]]`, §9.9.1).
    pub(crate) kept_objects: Vec<Value>,
    /// Set by host/script explicit GC requests when called from a nested
    /// non-collectable native frame; serviced at the next safe point.
    pub(crate) gc_requested: bool,
    /// The JIT tiers' switch, statistics and buffers (PERF-03/PERF-04).
    pub(crate) jit: super::jit::JitState,
}

const MEGA_CACHE_SIZE: usize = 1024;

#[derive(Clone, Copy, Debug, Default)]
struct MegaEntry {
    name: u32,
    writable: bool,
    cache: SiteCache,
}

#[inline]
fn mega_index(shape: u32, proto: u32, name: StringId) -> usize {
    let h = shape.wrapping_mul(0x9e37_79b9)
        ^ name.0.wrapping_mul(0x85eb_ca6b)
        ^ proto.wrapping_mul(0xc2b2_ae35);
    (h as usize) & (MEGA_CACHE_SIZE - 1)
}

fn stack_address() -> usize {
    let marker = 0u8;
    std::ptr::from_ref(&marker) as usize
}

impl VmState {
    /// The interpreter state of an agent copied from a realm snapshot
    /// (TD-267): what the snapshot's own agent held before it ran script.
    pub(crate) fn snapshot_copy(&self) -> VmState {
        VmState {
            lexical_generation: self.lexical_generation,
            ..VmState::default()
        }
    }

    /// Report everything the interpreter holds to the collector.
    pub(crate) fn trace(&self, tracer: &mut impl Tracer) {
        for &v in &self.stack {
            tracer.value(v);
        }
        for module in &self.modules {
            module.trace(tracer);
        }
        for frame in &self.frames {
            tracer.code(frame.code_id);
            tracer.env(frame.env);
            tracer.value(frame.this);
            tracer.value(frame.function);
            tracer.value(frame.new_target);
            tracer.value(frame.generator);
        }
        for job in self.jobs.iter().chain(&self.running_job) {
            for v in job.values() {
                tracer.value(v);
            }
        }
        for event in &self.rejections {
            tracer.value(Value::object(event.promise));
        }
        for waiter in &self.waiters {
            tracer.value(Value::object(waiter.buffer));
            tracer.value(Value::object(waiter.promise));
        }
        for &value in &self.kept_objects {
            tracer.value(value);
        }
    }
}

/// Whether a built-in's loop may collect: see [`Agent::loop_collect`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct LoopCollect(bool);

impl LoopCollect {
    /// A loop that never collects (its caller holds unrooted values).
    pub(crate) const NEVER: LoopCollect = LoopCollect(false);
}

/// What a callee is.
enum Callee {
    Closure(ObjectId),
    Native(NativeFn, ObjectId),
    NotCallable,
}

/// How the dispatch loop stopped.
enum Flow {
    /// The frame stack changed: reload the top frame.
    Switch,
    /// The run's first frame returned.
    Done(Value),
}

/// Arguments of a native call are copied out of the value stack (the
/// callee gets the whole agent); this many fit without allocating.
const INLINE_ARGS: usize = 8;

impl Agent {
    /// The running frames' code and next op, innermost first.
    pub(crate) fn vm_frames(&self) -> impl Iterator<Item = (&FunctionCode, u32)> {
        self.vm
            .frames
            .iter()
            .rev()
            .map(|frame| (&*frame.code, frame.pc))
    }

    /// Frame `index` (innermost first): its register locals visible at its
    /// current statement, and its running environment.
    pub(crate) fn debug_frame_view(&self, index: usize) -> Option<(Vec<(StringId, Value)>, EnvId)> {
        let frame = self.vm.frames.iter().rev().nth(index)?;
        let mut locals = Vec::new();
        if let Some(point) = frame.code.debug_point_before(frame.pc) {
            if let Some(table) = frame
                .code
                .debug
                .as_ref()
                .and_then(|debug| debug.locals.get(point.locals as usize))
            {
                for &(name, register) in table.iter() {
                    let slot = frame.base as usize + usize::from(register);
                    if let Some(&value) = self.vm.stack.get(slot) {
                        locals.push((name, value));
                    }
                }
            }
        }
        Some((locals, frame.env))
    }

    // ---- embedder API -------------------------------------------------

    /// Let `token` stop running script: loops and calls poll it, and a
    /// cancelled run ends with [`Abrupt::Cancelled`], which script cannot
    /// catch.
    pub fn set_cancellation(&mut self, token: Option<CancellationToken>) {
        self.vm.cancel = token;
    }

    /// Cancel running script after `steps` more safe points (loop back
    /// edges and calls), or never with `None`. Unlike a token this is
    /// deterministic, which tests and fuzzing need. The budget is shared
    /// by every run until it is set again.
    pub fn set_step_budget(&mut self, steps: Option<u64>) {
        self.vm.steps_left = steps;
    }

    /// Safe points left in the budget of [`Agent::set_step_budget`], if
    /// one is set: the difference across a run counts its loop back
    /// edges and calls.
    pub fn step_budget(&self) -> Option<u64> {
        self.vm.steps_left
    }

    /// Seed `Math.random`, which otherwise seeds itself from the clock
    /// on first use. Tests and fuzzing use this to be reproducible.
    pub fn set_random_seed(&mut self, seed: u64) {
        // xorshift needs a non-zero state.
        self.vm.random_state = seed | 1;
    }

    /// Fix the time `Date` reads as now, in milliseconds since the epoch,
    /// or return to the system clock with `None`. Tests and fuzzing use
    /// this to be reproducible.
    pub fn set_clock(&mut self, now: Option<f64>) {
        self.vm.clock = now.map(f64::floor);
    }

    /// Set the host's default local time to UTC plus `minutes` all year.
    /// Intl formatters can select a named time zone explicitly.
    pub fn set_time_zone_offset(&mut self, minutes: i32) {
        self.vm.time_zone_offset_ms = f64::from(minutes) * 60_000.0;
    }

    /// Turn the inline caches of property and global sites off or on.
    /// Results must not depend on it: this exists so tests can compare
    /// cached runs against the uncached lookups.
    pub fn set_inline_caches(&mut self, enabled: bool) {
        self.vm.caches_off = if enabled {
            None
        } else {
            Some(std::cell::Cell::new(0))
        };
    }

    /// Turn the interpreter fast paths of PERF-02 off or on: quickening,
    /// superinstructions, polymorphic property caches and call caches.
    /// Results must not depend on it; with them off the interpreter runs
    /// the reference path the differential tests compare against. Code
    /// compiled while they were on keeps its superinstructions and call
    /// sites (each has the meaning of the generic ops it stands for).
    pub fn set_fast_paths(&mut self, enabled: bool) {
        self.vm.fast_paths_off = !enabled;
    }

    /// Whether the interpreter fast paths are on (the default).
    pub fn fast_paths(&self) -> bool {
        !self.vm.fast_paths_off
    }

    /// Counts of the fast-path rewrites this agent has made.
    pub fn fast_path_stats(&self) -> FastPathStats {
        self.vm.fast_path_stats
    }

    /// Share `cache` with this agent: classic scripts it evaluates are
    /// kept in, and found in, the entries of `partition` (PERF-12). The
    /// partition must separate whatever must not observe each other's
    /// loads, such as sites (a hit is faster than a miss); `None`
    /// detaches the cache.
    pub fn set_code_cache(
        &mut self,
        cache: Option<(Rc<std::cell::RefCell<super::code_cache::CodeCache>>, &str)>,
    ) {
        self.vm.code_cache = cache.map(|(cache, partition)| super::code_cache::CodeCacheHandle {
            cache,
            partition: Rc::from(partition),
        });
    }

    pub(crate) fn code_cache_handle(&self) -> Option<super::code_cache::CodeCacheHandle> {
        self.vm.code_cache.clone()
    }

    /// Record superinstructions the compiler wrote.
    pub(crate) fn note_fused(&mut self, fused: usize) {
        self.vm.fast_path_stats.fused += fused as u64;
    }

    /// The ops of a function compiled from source, as debug text, for
    /// tests that check what the fast paths did to its code.
    #[doc(hidden)]
    pub fn debug_function_ops(&self, f: Value) -> Option<Vec<String>> {
        let closure = self.heap.closure(f.as_object()?)?;
        let code = self.heap.code(closure.code);
        Some(
            code.ops
                .iter()
                .map(|op| format!("{:?}", op.get()))
                .collect(),
        )
    }

    /// The cancellation token running script polls, if any.
    pub fn cancellation(&self) -> Option<CancellationToken> {
        self.vm.cancel.clone()
    }

    /// Whether another run nested inside native code still fits; the
    /// outermost run records where the Rust stack starts.
    fn enter_nested_run(&mut self) -> JsResult<()> {
        self.vm.safe_site = false;
        if self.vm.frames.is_empty() {
            self.vm.stack_base = stack_address();
            return Ok(());
        }
        if self.vm.native_depth >= self.vm.limits.max_native_depth
            || stack_address().abs_diff(self.vm.stack_base) > self.vm.limits.max_native_stack_bytes
        {
            return Err(self.throw(ErrorKind::RangeError, "Maximum call stack size exceeded"));
        }
        Ok(())
    }

    /// A RangeError when a native function recursing on its own (such as
    /// `JSON.stringify` on nested data) has used up the native stack
    /// budget of the run it is part of.
    pub(crate) fn check_native_stack(&mut self) -> JsResult<()> {
        if !self.vm.frames.is_empty()
            && stack_address().abs_diff(self.vm.stack_base) > self.vm.limits.max_native_stack_bytes
        {
            return Err(self.throw(ErrorKind::RangeError, "Maximum call stack size exceeded"));
        }
        Ok(())
    }

    /// The lexical environment of the running frame (for JIT hooks).
    pub(super) fn vm_frame_env(&self) -> EnvId {
        self.vm.frames.last().expect("a running frame").env
    }

    /// Forget that the next native call comes from a safe site: JIT hooks
    /// hold the frame in a copy the collector does not see.
    pub(super) fn vm_clear_safe_site(&mut self) {
        self.vm.safe_site = false;
    }

    /// Replace the interpreter's limits.
    pub fn set_vm_limits(&mut self, limits: VmLimits) {
        self.vm.limits = limits;
    }

    /// Run a compiled script and return its completion value. The run
    /// collects garbage at its safe points: every handle the caller keeps
    /// across this call must be rooted ([`Agent::root`]).
    pub fn run_script(&mut self, code: CodeId) -> JsResult<Value> {
        self.run_in_environment(code, self.global_env, Value::object(self.global_this()))
    }

    /// Run indirect `eval` code on `env` with the global `this`, from
    /// inside a native call.
    pub(crate) fn run_eval(&mut self, code: CodeId, env: EnvId) -> JsResult<Value> {
        self.run_in_environment(code, env, Value::object(self.global_this()))
    }

    pub(crate) fn run_in_environment(
        &mut self,
        code: CodeId,
        env: EnvId,
        this: Value,
    ) -> JsResult<Value> {
        self.enter_nested_run()?;
        let floor = self.vm.frames.len();
        let stack_floor = self.vm.stack.len();
        self.push_frame_for(
            code,
            env,
            this,
            Value::UNDEFINED,
            Value::UNDEFINED,
            stack_floor,
            0,
            0,
            false,
            stack_floor,
        )?;
        self.run(floor)
    }

    /// `Call(f, this, args)` from the host, collecting garbage at safe
    /// points like [`Agent::run_script`]. Native code that is itself
    /// running inside script calls [`Agent::call`] instead.
    pub fn call_from_host(&mut self, f: Value, this: Value, args: &[Value]) -> JsResult<Value> {
        match self.callee(f) {
            Callee::Closure(o) => {
                self.enter_nested_run()?;
                let floor = self.vm.frames.len();
                let args_at = self.vm.stack.len();
                self.vm.stack.extend_from_slice(args);
                if let Err(e) = self.push_closure_frame(
                    o,
                    this,
                    Value::UNDEFINED,
                    args_at,
                    args.len(),
                    0,
                    false,
                    args_at,
                ) {
                    self.vm.stack.truncate(args_at);
                    return Err(e);
                }
                self.run(floor)
            }
            _ => {
                // The host roots what it passes (see `run_script`).
                self.vm.safe_site = true;
                let result = self.call(f, this, args);
                self.vm.safe_site = false;
                result
            }
        }
    }

    // ---- calls from native code ----------------------------------------

    pub(crate) fn call_native(
        &mut self,
        behavior: NativeFn,
        f: ObjectId,
        this: Value,
        args: &[Value],
    ) -> JsResult<Value> {
        // Built-ins read their arguments' units through `&Heap`: ropes
        // among them are flattened here, where running out can fail.
        self.flatten_value(this)?;
        for &arg in args {
            self.flatten_value(arg)?;
        }
        self.vm.native_depth += 1;
        self.vm.native_from_safe_site = std::mem::take(&mut self.vm.safe_site);
        let saved = self.vm.native_new_target.take();
        let saved_function = self.vm.native_function.replace(f);
        let realm = self.heap.realm;
        self.switch_realm(self.native_realm(f));
        let result = behavior(self, this, args);
        self.switch_realm(realm);
        self.vm.native_new_target = saved;
        self.vm.native_function = saved_function;
        self.vm.native_depth -= 1;
        result
    }

    /// The realm a built-in function runs in: its own, except that bound
    /// functions and proxies run no code of their own (§10.4.1.1,
    /// §10.5.12) and stay in the caller's.
    #[inline]
    fn native_realm(&self, f: ObjectId) -> u16 {
        let object = self.heap.object(f);
        if object.realm == self.heap.realm {
            return object.realm;
        }
        match object.internal() {
            Some(Internal::Bound { .. } | Internal::Proxy { .. }) => self.heap.realm,
            _ => object.realm,
        }
    }

    /// The running built-in function object.
    pub fn active_function(&self) -> Option<ObjectId> {
        self.vm.native_function
    }

    /// `Construct(f, args, newTarget)` (§7.3.15).
    pub fn construct_with(
        &mut self,
        f: Value,
        args: &[Value],
        new_target: ObjectId,
    ) -> JsResult<Value> {
        if let Some(behavior) = self.native_constructor(f) {
            let f = f.as_object().expect("a constructor is an object");
            return self.construct_native(behavior, f, args, new_target);
        }
        let Callee::Closure(o) = self.callee(f) else {
            return self.type_error("value is not a constructor");
        };
        let nt = Value::object(new_target);
        let this = self.construct_this(o, nt)?;
        self.enter_nested_run()?;
        let floor = self.vm.frames.len();
        let args_at = self.vm.stack.len();
        self.vm.stack.extend_from_slice(args);
        if let Err(e) = self.push_closure_frame(o, this, nt, args_at, args.len(), 0, true, args_at)
        {
            self.vm.stack.truncate(args_at);
            return Err(e);
        }
        self.vm.native_depth += 1;
        let result = self.run(floor);
        self.vm.native_depth -= 1;
        result
    }

    /// `[[Construct]]` of a built-in constructor: its behavior runs with
    /// [`Agent::new_target`] set.
    pub(crate) fn construct_native(
        &mut self,
        behavior: NativeFn,
        f: ObjectId,
        args: &[Value],
        new_target: ObjectId,
    ) -> JsResult<Value> {
        for &arg in args {
            self.flatten_value(arg)?;
        }
        self.vm.native_depth += 1;
        let saved = self.vm.native_new_target.replace(new_target);
        let saved_function = self.vm.native_function.replace(f);
        let realm = self.heap.realm;
        self.switch_realm(self.native_realm(f));
        let result = behavior(self, Value::UNDEFINED, args);
        self.switch_realm(realm);
        self.vm.native_new_target = saved;
        self.vm.native_function = saved_function;
        self.vm.native_depth -= 1;
        result
    }

    fn construct_native_at(
        &mut self,
        behavior: NativeFn,
        f: ObjectId,
        args_at: usize,
        argc: usize,
        new_target: ObjectId,
    ) -> JsResult<Value> {
        let args = self.vm.stack[args_at..args_at + argc].to_vec();
        self.construct_native(behavior, f, &args, new_target)
    }

    /// The `NewTarget` of the running built-in: `None` when it was called
    /// as a function.
    pub fn new_target(&self) -> Option<ObjectId> {
        self.vm.native_new_target
    }

    /// `IsConstructor(value)` (§7.2.4).
    pub fn is_constructor_value(&self, value: Value) -> bool {
        value.as_object().is_some_and(|o| self.is_constructor(o))
    }

    /// The behavior of `f` if it is a built-in constructor.
    fn native_constructor(&self, f: Value) -> Option<NativeFn> {
        let object = self.heap.object(f.as_object()?);
        if object.has_flag(crate::runtime::FLAG_NATIVE_CONSTRUCTOR) {
            object.native()
        } else {
            None
        }
    }

    /// Run a closure to completion inside native code. No collection
    /// happens in the nested run.
    pub(crate) fn call_closure(
        &mut self,
        f: ObjectId,
        this: Value,
        args: &[Value],
    ) -> JsResult<Value> {
        self.enter_nested_run()?;
        let floor = self.vm.frames.len();
        let args_at = self.vm.stack.len();
        self.vm.stack.extend_from_slice(args);
        if let Err(e) = self.push_closure_frame(
            f,
            this,
            Value::UNDEFINED,
            args_at,
            args.len(),
            0,
            false,
            args_at,
        ) {
            self.vm.stack.truncate(args_at);
            return Err(e);
        }
        self.vm.native_depth += 1;
        let result = self.run(floor);
        self.vm.native_depth -= 1;
        result
    }

    /// `Construct(f, args)` with `f` as the new target.
    pub fn construct(&mut self, f: Value, args: &[Value]) -> JsResult<Value> {
        if let Some(behavior) = self.native_constructor(f) {
            let target = f.as_object().expect("a constructor is an object");
            return self.construct_native(behavior, target, args, target);
        }
        let Callee::Closure(o) = self.callee(f) else {
            return self.type_error("value is not a constructor");
        };
        let this = self.construct_this(o, f)?;
        self.enter_nested_run()?;
        let floor = self.vm.frames.len();
        let args_at = self.vm.stack.len();
        self.vm.stack.extend_from_slice(args);
        if let Err(e) = self.push_closure_frame(o, this, f, args_at, args.len(), 0, true, args_at) {
            self.vm.stack.truncate(args_at);
            return Err(e);
        }
        self.vm.native_depth += 1;
        let result = self.run(floor);
        self.vm.native_depth -= 1;
        result
    }

    // ---- functions ------------------------------------------------------

    fn callee(&self, f: Value) -> Callee {
        let Some(o) = f.as_object() else {
            return Callee::NotCallable;
        };
        let object = self.heap.object(o);
        if object.closure_index().is_some() {
            Callee::Closure(o)
        } else if let Some(native) = object.native() {
            Callee::Native(native, o)
        } else {
            Callee::NotCallable
        }
    }

    /// A function object for `code` closing over `env`.
    pub(crate) fn new_closure(
        &mut self,
        code_id: CodeId,
        env: EnvId,
        this: Value,
    ) -> JsResult<ObjectId> {
        use crate::runtime::{Closure, FLAG_CLOSURE, Object};
        let code = Rc::clone(self.heap.code(code_id));
        let this = if code.kind == FunctionKind::Arrow {
            this
        } else {
            Value::UNINITIALIZED
        };
        self.heap.charge(std::mem::size_of::<Closure>())?;
        let closure = self.heap.closures.alloc(Closure {
            code: code_id,
            env,
            this,
            home: Value::UNDEFINED,
        })?;
        let proto = if code.generator && code.is_async {
            self.intrinsics.async_generator_function_prototype
        } else if code.generator {
            self.intrinsics.generator_function_prototype
        } else if code.is_async {
            self.intrinsics.async_function_prototype
        } else {
            self.intrinsics.function_prototype
        };
        let mut object = Object::new(Class::Function, Some(proto));
        object.set_flag(FLAG_CLOSURE, true);
        object.length = closure;
        let f = self.heap.alloc_object(object)?;
        let length_key = PropertyKey::String(self.names.length);
        self.define_property_or_throw(
            f,
            length_key,
            PropertyDescriptor::data_with(
                Value::number(f64::from(code.length)),
                false,
                false,
                true,
            ),
        )?;
        let name_key = PropertyKey::String(self.names.name);
        self.define_property_or_throw(
            f,
            name_key,
            PropertyDescriptor::data_with(Value::string(code.name), false, false, true),
        )?;
        if (code.kind == FunctionKind::Normal && !code.is_async) || code.generator {
            // The object itself is created on first use (see
            // `realize_function_prototype`); most functions never need it.
            let prototype_key = PropertyKey::String(self.names.prototype);
            self.define_property_or_throw(
                f,
                prototype_key,
                PropertyDescriptor::data_with(Value::UNINITIALIZED, true, false, false),
            )?;
        }
        Ok(f)
    }

    /// `GetTemplateObject`: the frozen array of cooked strings with its
    /// frozen `raw` array.
    fn template_object(&mut self, cooked: &[Value], raw: &[Value]) -> JsResult<ObjectId> {
        use crate::runtime::IntegrityLevel;
        let raw = self.create_array_from_list(raw)?;
        self.set_integrity_level(raw, IntegrityLevel::Frozen)?;
        let template = self.create_array_from_list(cooked)?;
        let key = PropertyKey::String(self.heap.intern_str("raw")?);
        self.define_property_or_throw(
            template,
            key,
            PropertyDescriptor {
                value: Some(Value::object(raw)),
                writable: Some(false),
                enumerable: Some(false),
                configurable: Some(false),
                ..Default::default()
            },
        )?;
        self.set_integrity_level(template, IntegrityLevel::Frozen)?;
        Ok(template)
    }

    /// The object and private name of a private field access.
    fn private_operands(
        &mut self,
        object: Value,
        key: Value,
    ) -> JsResult<(ObjectId, crate::runtime::SymbolId)> {
        let Kind::Symbol(name) = key.kind() else {
            unreachable!("the compiler loads a private name")
        };
        match object.as_object() {
            Some(o) => Ok((o, name)),
            None => self.type_error("cannot use a private member on a non-object"),
        }
    }

    /// Whether `o` carries `brand`: a private name it must own, or the
    /// class it must be (static private methods).
    fn has_brand(&self, o: ObjectId, brand: Value) -> bool {
        match brand.kind() {
            Kind::Symbol(name) => self.private_has(o, name),
            _ => brand.as_object() == Some(o),
        }
    }

    /// Whether `new` accepts `o`.
    fn is_constructor(&self, o: ObjectId) -> bool {
        self.heap.closure(o).is_some_and(|closure| {
            let code = self.heap.code(closure.code);
            code.kind.is_constructor() && !code.generator && !code.is_async
        }) || self.native_constructor(Value::object(o)).is_some()
    }

    /// The parent constructor a `super()` call constructs.
    fn super_constructor(&mut self, f: Value) -> JsResult<ObjectId> {
        match f.as_object().filter(|o| self.is_constructor(*o)) {
            Some(o) => Ok(o),
            None => self.type_error("Super constructor is not a constructor"),
        }
    }

    /// `ClassDefinitionEvaluation` steps 5 to 14: create the prototype
    /// object and link constructor and prototype to the heritage (absent
    /// for a class without `extends`). Returns the prototype object.
    fn class_setup(&mut self, f: ObjectId, heritage: Option<Value>) -> JsResult<ObjectId> {
        let prototype_key = PropertyKey::String(self.names.prototype);
        let (proto_parent, constructor_parent) = match heritage {
            None => (
                Some(self.intrinsics.object_prototype),
                self.intrinsics.function_prototype,
            ),
            Some(Value::NULL) => (None, self.intrinsics.function_prototype),
            Some(value) => {
                let Some(parent) = value.as_object().filter(|o| self.is_constructor(*o)) else {
                    return self.type_error("Class extends value is not a constructor or null");
                };
                let parent_prototype = self.get(parent, prototype_key)?;
                let proto_parent = match parent_prototype.as_object() {
                    Some(o) => Some(o),
                    None if parent_prototype == Value::NULL => None,
                    None => {
                        return self.type_error(
                            "Class extends value does not have a valid prototype property",
                        );
                    }
                };
                (proto_parent, parent)
            }
        };
        let proto = self.new_object_with(proto_parent)?;
        self.set_prototype_of(f, Some(constructor_parent))?;
        self.define_property_or_throw(
            f,
            prototype_key,
            PropertyDescriptor::data_with(Value::object(proto), false, false, false),
        )?;
        let constructor_key = PropertyKey::String(self.names.constructor);
        self.define_property_or_throw(
            proto,
            constructor_key,
            PropertyDescriptor::data_with(Value::object(f), true, false, true),
        )?;
        Ok(proto)
    }

    /// `OrdinaryCreateFromConstructor(newTarget, "%Object.prototype%")`.
    /// A derived class constructor gets no object: `super()` binds its
    /// `this`.
    fn construct_this(&mut self, f: ObjectId, new_target: Value) -> JsResult<Value> {
        // Part of the callee's `[[Construct]]`, so in its realm.
        let realm = self.heap.realm;
        self.switch_realm(self.heap.object(f).realm);
        let result = self.construct_this_in_realm(f, new_target);
        self.switch_realm(realm);
        result
    }

    fn construct_this_in_realm(&mut self, f: ObjectId, new_target: Value) -> JsResult<Value> {
        let closure = self.heap.closure(f).expect("caller checked for a closure");
        let code = self.heap.code(closure.code);
        let kind = code.kind;
        if !kind.is_constructor() || code.generator || code.is_async {
            return self.type_error("value is not a constructor");
        }
        if kind == FunctionKind::DerivedConstructor {
            return Ok(Value::UNINITIALIZED);
        }
        let source = new_target.as_object().unwrap_or(f);
        let prototype = self.get(source, PropertyKey::String(self.names.prototype))?;
        let prototype = match prototype.as_object() {
            Some(prototype) => prototype,
            None => crate::runtime::intrinsic_in_function_realm(
                self,
                source,
                self.intrinsics.object_prototype,
            )?,
        };
        Ok(Value::object(self.new_object_with(Some(prototype))?))
    }

    #[allow(clippy::too_many_arguments, reason = "one frame's whole state")]
    fn push_closure_frame(
        &mut self,
        f: ObjectId,
        this: Value,
        new_target: Value,
        args_at: usize,
        argc: usize,
        ret: Reg,
        construct: bool,
        floor: usize,
    ) -> JsResult<()> {
        // The callee's realm supplies the global `this`, wrapper
        // prototypes and the errors of a failed call (§10.2.1).
        let realm = self.heap.realm;
        self.switch_realm(self.heap.object(f).realm);
        let result = self
            .push_closure_frame_in_realm(f, this, new_target, args_at, argc, ret, construct, floor);
        self.switch_realm(realm);
        if result.is_ok() {
            self.vm
                .frames
                .last_mut()
                .expect("the new frame")
                .caller_realm = realm;
        }
        result
    }

    #[allow(clippy::too_many_arguments, reason = "one frame's whole state")]
    fn push_closure_frame_in_realm(
        &mut self,
        f: ObjectId,
        this: Value,
        new_target: Value,
        args_at: usize,
        argc: usize,
        ret: Reg,
        construct: bool,
        floor: usize,
    ) -> JsResult<()> {
        let closure = self.heap.closure(f).expect("caller checked for a closure");
        let code = self.heap.code(closure.code);
        if !construct && code.kind.is_class_constructor() {
            return self.type_error("Class constructor cannot be invoked without 'new'");
        }
        let this = if code.kind == FunctionKind::Arrow {
            closure.this
        } else if code.strict || this.as_object().is_some() {
            this
        } else if this.is_nullish() {
            Value::object(self.global_this())
        } else {
            Value::object(self.to_object(this)?)
        };
        self.push_frame_for(
            closure.code,
            closure.env,
            this,
            Value::object(f),
            new_target,
            args_at,
            argc,
            ret,
            construct,
            floor,
        )
    }

    #[allow(clippy::too_many_arguments, reason = "one frame's whole state")]
    fn push_frame_for(
        &mut self,
        code_id: CodeId,
        env: EnvId,
        this: Value,
        function: Value,
        new_target: Value,
        args_at: usize,
        argc: usize,
        ret: Reg,
        construct: bool,
        floor: usize,
    ) -> JsResult<()> {
        let code = Rc::clone(self.heap.code(code_id));
        let base = self.vm.stack.len();
        let registers = usize::from(code.registers);
        if self.vm.frames.len() >= self.vm.limits.max_frames
            || base + registers > self.vm.limits.max_stack_values
        {
            return Err(self.throw(ErrorKind::RangeError, "Maximum call stack size exceeded"));
        }
        self.reserve_stacks(registers)?;
        self.vm.stack.resize(base + registers, Value::UNDEFINED);
        let copied = argc.min(usize::from(code.params));
        self.vm.stack.copy_within(args_at..args_at + copied, base);
        let realm = self.frame_realm(function);
        // The stack limit keeps every index within `u32`.
        self.vm.frames.push(Frame {
            code,
            code_id,
            pc: 0,
            base: base as u32,
            floor: floor as u32,
            args_at: args_at as u32,
            argc: argc as u32,
            env,
            depth: 0,
            ret,
            construct,
            this,
            function,
            new_target,
            generator: Value::UNDEFINED,
            resumed: false,
            realm,
            caller_realm: self.heap.realm,
        });
        Ok(())
    }

    /// The realm a frame for `function` runs in.
    fn frame_realm(&self, function: Value) -> u16 {
        function
            .as_object()
            .map_or(self.heap.realm, |f| self.heap.object(f).realm)
    }

    // ---- running --------------------------------------------------------

    /// Run until the frame stack is back to `floor` frames, then return
    /// to the realm of the caller.
    fn run(&mut self, floor: usize) -> JsResult<Value> {
        let realm = self.heap.realm;
        let result = self.run_frames(floor);
        self.switch_realm(realm);
        result
    }

    fn run_frames(&mut self, floor: usize) -> JsResult<Value> {
        loop {
            let frame = self.vm.frames.last().expect("a frame to run");
            // Every change of the running frame comes back here.
            let realm = frame.realm;
            self.switch_realm(realm);
            let frame = self.vm.frames.last().expect("a frame to run");
            let code = Rc::clone(&frame.code);
            let base = frame.base as usize;
            let mut pc = frame.pc as usize;
            match self.dispatch(&code, base, &mut pc, floor) {
                Ok(Flow::Switch) => {}
                Ok(Flow::Done(value)) => return Ok(value),
                Err(abrupt) => {
                    // Frames above the faulting one (a callee whose frame
                    // could not finish setting up) do not exist: the
                    // faulting frame is the top one.
                    self.vm.frames.last_mut().expect("the faulting frame").pc = pc as u32;
                    self.unwind(floor, abrupt)?;
                }
            }
        }
    }

    /// Find a handler for `abrupt` in the frames above `floor`, dropping
    /// the frames that have none.
    fn unwind(&mut self, floor: usize, abrupt: Abrupt) -> JsResult<()> {
        let Abrupt::Throw(value) = abrupt else {
            // Out of memory and cancellation are not catchable.
            self.pop_frames_to(floor);
            return Err(abrupt);
        };
        while self.vm.frames.len() > floor {
            let frame = self.vm.frames.last().expect("checked above");
            // `pc` is past the faulting op.
            let at = frame.pc.saturating_sub(1);
            let handler = frame
                .code
                .handlers
                .iter()
                .find(|h| h.start <= at && at < h.end)
                .copied();
            match handler {
                Some(h) => {
                    let mut env = frame.env;
                    let mut depth = frame.depth;
                    while depth > h.scope_depth {
                        env = self.env_outer_n(env, 1);
                        depth -= 1;
                    }
                    let frame = self.vm.frames.last_mut().expect("checked above");
                    frame.env = env;
                    frame.depth = depth;
                    frame.pc = h.target;
                    let slot = frame.base as usize + usize::from(h.exception);
                    self.vm.stack[slot] = value;
                    return Ok(());
                }
                None => {
                    let frame = self.vm.frames.pop().expect("checked above");
                    self.vm.stack.truncate(frame.floor as usize);
                }
            }
        }
        Err(Abrupt::Throw(value))
    }

    fn pop_frames_to(&mut self, floor: usize) {
        while self.vm.frames.len() > floor {
            let frame = self.vm.frames.pop().expect("checked above");
            self.vm.stack.truncate(frame.floor as usize);
        }
    }

    /// Make room on the value stack for `values` more values (plus slack
    /// for the few values native helpers root there) and on the frame
    /// stack for one more frame, charging any growth to the heap budget
    /// before it happens (TD-102).
    fn reserve_stacks(&mut self, values: usize) -> JsResult<()> {
        const SLACK: usize = 128;
        let stack = &self.vm.stack;
        let limit = self.vm.limits.max_stack_values.saturating_add(SLACK);
        let needed = stack.len().saturating_add(values).saturating_add(SLACK);
        let mut grow_values = 0;
        if needed > stack.capacity() {
            let target = needed
                .max(stack.capacity().saturating_mul(2))
                .min(limit.max(needed));
            grow_values = target - stack.len();
        }
        let frames = &self.vm.frames;
        let mut grow_frames = 0;
        if frames.len() == frames.capacity() {
            let target = (frames.capacity().saturating_mul(2))
                .max(16)
                .min(self.vm.limits.max_frames.saturating_add(1));
            grow_frames = target.saturating_sub(frames.len()).max(1);
        }
        if grow_values == 0 && grow_frames == 0 {
            return Ok(());
        }
        self.vm
            .stack
            .try_reserve_exact(grow_values)
            .map_err(|_| Abrupt::OutOfMemory)?;
        self.vm
            .frames
            .try_reserve_exact(grow_frames)
            .map_err(|_| Abrupt::OutOfMemory)?;
        self.charge_stacks()
    }

    /// Charge stack capacity the budget has not seen yet: growth that
    /// [`Self::reserve_stacks`] did not cover is caught at the next
    /// safe point.
    fn charge_stacks(&mut self) -> JsResult<()> {
        let bytes = self.vm.stack.capacity() * std::mem::size_of::<Value>()
            + self.vm.frames.capacity() * std::mem::size_of::<Frame>();
        if bytes > self.heap.stack_bytes {
            self.heap
                .charge(bytes - self.heap.stack_bytes)
                .map_err(|_| Abrupt::OutOfMemory)?;
            self.heap.stack_bytes = bytes;
        }
        Ok(())
    }

    /// Poll for cancellation, and collect if the heap asks for it and no
    /// native code is on the stack.
    fn safepoint(&mut self) -> JsResult<()> {
        self.check_native_work()?;
        self.charge_stacks()?;
        if self.vm.native_depth == self.vm.collect_floor
            && (self.should_collect() || self.vm.gc_requested)
        {
            if std::mem::take(&mut self.vm.gc_requested) {
                self.collect_full_at_safe_point()?;
            } else {
                self.collect_at_safe_point()?;
            }
        }
        // Ropes flattened since the last allocation are charged late.
        if self.heap.over_limit() {
            if self.vm.native_depth == self.vm.collect_floor {
                self.collect_full_at_safe_point()?;
            }
            if self.heap.over_limit() {
                return Err(Abrupt::OutOfMemory);
            }
        }
        Ok(())
    }

    /// Poll cancellation and spend one step for work in a host operation.
    pub fn check_native_work(&mut self) -> JsResult<()> {
        self.spend_native_work(1)
    }

    /// Poll cancellation and charge a bounded batch of host work.
    pub fn spend_native_work(&mut self, steps: u64) -> JsResult<()> {
        if self
            .vm
            .cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(Abrupt::Cancelled);
        }
        if let Some(left) = &mut self.vm.steps_left {
            *left = left.checked_sub(steps).ok_or(Abrupt::Cancelled)?;
        }
        Ok(())
    }

    /// The key that makes a cache entry trustworthy: collections reuse
    /// shape and object ids, a change to a prototype object changes what
    /// its heirs inherit, and a new global lexical binding can shadow a
    /// cached property of the global object.
    fn cache_epoch(&self) -> u32 {
        if let Some(counter) = &self.vm.caches_off {
            counter.set(counter.get().wrapping_add(1));
            return counter.get();
        }
        // Wrapping is fine: a stale entry would need 2³² events between
        // two uses of one site to be mistaken for a fresh one.
        (self.heap.collections() as u32)
            .wrapping_add(self.vm.lexical_generation)
            .wrapping_add(self.heap.proto_epoch)
            .wrapping_add(1)
    }

    /// The op at `at` has just run on Number operands: write its quickened
    /// form over it, unless the fast paths are off or this code has
    /// deoptimized too often.
    #[inline]
    fn quicken_at(&mut self, code: &FunctionCode, at: usize) {
        if self.vm.fast_paths_off || code.deopts.get() >= MAX_DEOPTS {
            return;
        }
        let cell = &code.ops[at];
        if let Some(quick) = fast_path::quicken(cell.get()) {
            cell.set(quick);
            self.vm.fast_path_stats.quickened += 1;
        }
    }

    /// The guard of the quickened op at `at` failed: write its generic op
    /// back.
    #[cold]
    fn deopt_at(&mut self, code: &FunctionCode, at: usize) {
        let cell = &code.ops[at];
        cell.set(fast_path::generic(cell.get()));
        code.deopts.set(code.deopts.get().saturating_add(1));
        self.vm.fast_path_stats.deopts += 1;
    }

    /// The key that makes a call cache entry trustworthy: a function
    /// object's id is reused only after a collection. `None` while caches
    /// or fast paths are off.
    fn call_epoch(&self) -> Option<u32> {
        if self.vm.caches_off.is_some() || self.vm.fast_paths_off {
            return None;
        }
        // Wrapping is fine for the reason given in `cache_epoch`.
        Some((self.heap.collections() as u32).wrapping_add(1))
    }

    /// Remember the function a call site is about to call, if the cached
    /// path can call it: a built-in, or a closure that is neither an arrow
    /// function (its `this` is its own) nor a class constructor (a call
    /// throws).
    fn fill_call_cache(&mut self, cell: &std::cell::Cell<CallCache>, f: Value) {
        let (Some(epoch), Some(o)) = (self.call_epoch(), f.as_object()) else {
            return;
        };
        let entry = match self.callee(f) {
            Callee::Closure(_) => {
                let closure = self.heap.closure(o).expect("a closure");
                let code = self.heap.code(closure.code);
                if code.kind == FunctionKind::Arrow || code.kind.is_class_constructor() {
                    return;
                }
                CallCache {
                    kind: CallCacheKind::Closure,
                    strict: code.strict,
                    realm: self.heap.object(o).realm,
                    epoch,
                    callee: o.0,
                    code: closure.code.0,
                    env: closure.env.0,
                    native: None,
                }
            }
            Callee::Native(behavior, _) => CallCache {
                kind: CallCacheKind::Native,
                epoch,
                callee: o.0,
                native: Some(behavior),
                ..CallCache::default()
            },
            Callee::NotCallable => return,
        };
        cell.set(entry);
        self.vm.fast_path_stats.call_cache_fills += 1;
    }

    /// The entry of `site` that describes a receiver with `shape` and
    /// prototype `proto` in cache epoch `epoch`: the inline entry, or one
    /// of a polymorphic site's older ones.
    #[inline]
    fn site_probe(
        &self,
        site: &NamedSite,
        shape: u32,
        proto: u32,
        epoch: u32,
    ) -> Option<SiteCache> {
        let hit = |entry: &SiteCache| {
            entry.kind != CacheKind::Empty
                && entry.shape == shape
                && entry.epoch == epoch
                && (entry.kind == CacheKind::Own || entry.proto == proto)
        };
        let primary = site.cache.get();
        if hit(&primary) {
            return Some(primary);
        }
        if self.vm.fast_paths_off {
            return None;
        }
        site.poly.get()?.iter().map(std::cell::Cell::get).find(hit)
    }

    /// Probe the global megamorphic property stub cache for `(name, shape, proto)`
    /// in `epoch`. Writes accept only writable own data slots or cached adds.
    #[inline]
    fn mega_probe(
        &self,
        name: StringId,
        shape: u32,
        proto: u32,
        epoch: u32,
        for_write: bool,
    ) -> Option<SiteCache> {
        if self.vm.fast_paths_off {
            return None;
        }
        let table = self.vm.mega_cache.as_deref()?;
        let entry = table[mega_index(shape, proto, name)];
        let cache = entry.cache;
        if cache.kind == CacheKind::Empty
            || entry.name != name.0
            || cache.epoch != epoch
            || cache.shape != shape
            || (cache.kind != CacheKind::Own && cache.proto != proto)
        {
            return None;
        }
        let ok = if for_write {
            (cache.kind == CacheKind::Own && entry.writable) || cache.kind == CacheKind::Add
        } else {
            cache.kind == CacheKind::Own || cache.kind == CacheKind::Inherited
        };
        ok.then_some(cache)
    }

    /// Record a displaced property cache entry in the lazily allocated global
    /// megamorphic stub cache (charged to the heap on first allocation).
    fn mega_fill(&mut self, name: StringId, entry: SiteCache, writable: bool) {
        if self.vm.fast_paths_off {
            return;
        }
        if self.vm.mega_cache.is_none() {
            let bytes = std::mem::size_of::<[MegaEntry; MEGA_CACHE_SIZE]>();
            if self.heap.charge(bytes).is_err() {
                return;
            }
            self.vm.mega_cache = Some(Box::new([MegaEntry::default(); MEGA_CACHE_SIZE]));
        }
        if let Some(table) = self.vm.mega_cache.as_deref_mut() {
            table[mega_index(entry.shape, entry.proto, name)] = MegaEntry {
                name: name.0,
                writable,
                cache: entry,
            };
            self.vm.fast_path_stats.megamorphic_fills += 1;
        }
    }

    /// Write `entry` as the inline entry of `site`. A live inline entry
    /// for another shape moves to the polymorphic entries (allocated and
    /// charged on first use), the oldest of which is dropped, and spills
    /// into the global megamorphic stub cache.
    fn site_fill(&mut self, site: &NamedSite, entry: SiteCache, writable: bool) {
        let primary = site.cache.get();
        let displace = !self.vm.fast_paths_off
            && primary.kind != CacheKind::Empty
            && primary.epoch == entry.epoch
            && primary.shape != entry.shape;
        if displace {
            let poly = match site.poly.get() {
                Some(poly) => Some(poly),
                None if self.heap.charge(POLY_BYTES).is_ok() => {
                    self.vm.fast_path_stats.polymorphic_sites += 1;
                    Some(site.poly.get_or_init(Box::default))
                }
                None => None,
            };
            if let Some(poly) = poly {
                for i in (1..POLY_ENTRIES).rev() {
                    poly[i].set(poly[i - 1].get());
                }
                poly[0].set(primary);
            }
            self.mega_fill(site.name, entry, writable);
        }
        site.cache.set(entry);
    }

    fn name_of(&self, code: &FunctionCode, index: u32) -> StringId {
        code.constants[index as usize]
            .as_string()
            .expect("name operands are strings")
    }

    #[allow(clippy::too_many_lines, reason = "the dispatch loop is one match")]
    fn dispatch(
        &mut self,
        code: &FunctionCode,
        base: usize,
        pc_out: &mut usize,
        floor: usize,
    ) -> JsResult<Flow> {
        let mut pc = *pc_out;
        let mut env = self.vm.frames.last().expect("a frame to run").env;

        macro_rules! reg {
            ($r:expr) => {
                self.vm.stack[base + usize::from($r)]
            };
        }
        // Evaluate a fallible operation, recording where it failed.
        macro_rules! t {
            ($e:expr) => {
                match $e {
                    Ok(v) => v,
                    Err(e) => {
                        *pc_out = pc;
                        return Err(Abrupt::from(e));
                    }
                }
            };
        }
        macro_rules! jump {
            ($target:expr) => {
                pc = $target as usize
            };
        }
        macro_rules! frame {
            () => {
                self.vm.frames.last_mut().expect("a frame to run")
            };
        }
        // A loop's back edge: run the loop in compiled code if there is
        // code for its header (PERF-03).
        macro_rules! jit_reenter {
            () => {
                if self.vm.jit.enabled() {
                    pc = match self.jit_enter(code, base, pc) {
                        Ok(next) => next,
                        Err((abrupt, at)) => {
                            *pc_out = at;
                            return Err(abrupt);
                        }
                    };
                }
            };
        }
        // A quickened op's guard failed: write its generic op back and run
        // that instead (PERF-02).
        macro_rules! deopt {
            () => {{
                pc -= 1;
                self.deopt_at(code, pc);
                continue;
            }};
        }

        // Compiled code for this frame runs first, if it can start here
        // (PERF-03).
        if self.vm.jit.enabled() {
            pc = match self.jit_enter(code, base, pc) {
                Ok(next) => next,
                Err((abrupt, at)) => {
                    *pc_out = at;
                    return Err(abrupt);
                }
            };
        }
        loop {
            let op = code.ops[pc].get();
            pc += 1;
            match op {
                Op::Const { dst, index } => reg!(dst) = code.constants[index as usize],
                Op::Undefined { dst } => reg!(dst) = Value::UNDEFINED,
                Op::Uninit { dst } => reg!(dst) = Value::UNINITIALIZED,
                Op::Int { dst, value } => reg!(dst) = Value::number(f64::from(value)),
                Op::Move { dst, src } => reg!(dst) = reg!(src),
                Op::This { dst } => reg!(dst) = frame!().this,
                Op::NewTarget { dst } => reg!(dst) = frame!().new_target,
                Op::Callee { dst } => reg!(dst) = frame!().function,
                Op::CheckTdz { src, name } => {
                    if reg!(src) == Value::UNINITIALIZED {
                        let name = self.name_of(code, name);
                        t!(Err(self.tdz_error(name)));
                    }
                }
                Op::ConstAssign { name } => {
                    let name = self.name_of(code, name);
                    let text = format!(
                        "assignment to constant variable {}",
                        self.heap.string(name).to_text()
                    );
                    t!(Err(self.throw(ErrorKind::TypeError, &text)));
                }

                Op::GetSlot { dst, hops, slot } => {
                    let scope = self.env_outer_n(env, hops);
                    let value = self.env_slot(scope, slot);
                    if value == Value::UNINITIALIZED {
                        let (name, _) = self.env_slot_binding(scope, slot);
                        t!(Err(self.tdz_error(name)));
                    }
                    reg!(dst) = value;
                }
                Op::ImportMeta { dst, hops, slot } => {
                    let module = self.env_outer_n(env, hops);
                    let mut value = self.env_slot(module, slot);
                    if value == Value::UNINITIALIZED {
                        value = Value::object(t!(self.new_object_with(None)));
                        self.set_env_slot(module, slot, value);
                    }
                    reg!(dst) = value;
                }
                Op::ImportCall {
                    dst,
                    source,
                    options,
                } => {
                    t!(self.safepoint());
                    reg!(dst) = t!(self.queue_dynamic_import(env, reg!(source), reg!(options)));
                }
                Op::SetSlot { src, hops, slot } => {
                    let scope = self.env_outer_n(env, hops);
                    let (name, flags) = self.env_slot_binding(scope, slot);
                    if flags & BINDING_IMPORT != 0 {
                        t!(self.type_error::<()>("assignment to an imported binding"));
                    }
                    if self.env_slot(scope, slot) == Value::UNINITIALIZED {
                        t!(Err(self.tdz_error(name)));
                    }
                    if flags & BINDING_MUTABLE != 0 {
                        let value = reg!(src);
                        self.set_env_slot(scope, slot, value);
                    } else if code.strict || flags & BINDING_STRICT != 0 {
                        let text = format!(
                            "assignment to constant variable {}",
                            self.heap.string(name).to_text()
                        );
                        t!(Err(self.throw(ErrorKind::TypeError, &text)));
                    }
                }
                Op::InitSlot { src, hops, slot } => {
                    let scope = self.env_outer_n(env, hops);
                    let value = reg!(src);
                    self.set_env_slot(scope, slot, value);
                }
                Op::PushScope { scope } => {
                    let names = &code.scopes[scope as usize];
                    env = t!(self.new_scope_environment(Some(env), names, Value::UNINITIALIZED));
                    let frame = frame!();
                    frame.env = env;
                    frame.depth += 1;
                }
                Op::PopScope => {
                    env = self.env_outer_n(env, 1);
                    let frame = frame!();
                    frame.env = env;
                    frame.depth -= 1;
                }
                Op::CopyScope => {
                    env = t!(self.copy_scope_environment(env));
                    frame!().env = env;
                }

                Op::GetName { dst, name } => {
                    let name = self.name_of(code, name);
                    let reference = t!(self.resolve_binding(env, name, code.strict));
                    reg!(dst) = t!(self.get_value(&reference));
                }
                Op::TypeofName { dst, name } => {
                    let name = self.name_of(code, name);
                    let reference = t!(self.resolve_binding(env, name, code.strict));
                    let value = if reference.base == ReferenceBase::Unresolvable {
                        Value::UNDEFINED
                    } else {
                        t!(self.get_value(&reference))
                    };
                    reg!(dst) = t!(self.type_of_value(value));
                }
                Op::SetName { src, name } => {
                    let name = self.name_of(code, name);
                    let reference = t!(self.resolve_binding(env, name, code.strict));
                    let value = reg!(src);
                    t!(self.put_value(&reference, value));
                }
                Op::SetNameIn { base, src, name } => {
                    let name = self.name_of(code, name);
                    let value = reg!(src);
                    let ref_base = match reg!(base).as_number() {
                        Some(n) => ReferenceBase::Environment(EnvId(n as u32)),
                        None => ReferenceBase::Unresolvable,
                    };
                    let reference = Reference {
                        base: ref_base,
                        name: PropertyKey::String(name),
                        strict: code.strict,
                        this_value: None,
                    };
                    t!(self.put_value(&reference, value));
                }
                Op::GetNameIn { dst, base, name } => {
                    let name = self.name_of(code, name);
                    let ref_base = match reg!(base).as_number() {
                        Some(n) => ReferenceBase::Environment(EnvId(n as u32)),
                        None => ReferenceBase::Unresolvable,
                    };
                    let reference = Reference {
                        base: ref_base,
                        name: PropertyKey::String(name),
                        strict: code.strict,
                        this_value: None,
                    };
                    reg!(dst) = t!(self.get_value(&reference));
                }
                Op::GetGlobal { dst, site } => {
                    reg!(dst) = t!(self.get_global(code, site));
                }
                Op::SetGlobal { src, site } => {
                    let value = reg!(src);
                    t!(self.set_global(code, site, value));
                }
                Op::CheckGlobal { name, kind } => {
                    let name = self.name_of(code, name);
                    t!(self.check_global_declaration(name, kind));
                }
                Op::CheckGlobalVarName { name } => {
                    let name = self.name_of(code, name);
                    if self.has_lexical_declaration(self.global_env, name) {
                        t!(Err(self.redeclaration(name)));
                    }
                }
                Op::DeclareGlobal { name, kind } => {
                    let name = self.name_of(code, name);
                    t!(self.declare_global(name, kind));
                }
                Op::InitGlobalFunction { src, name } => {
                    let name = self.name_of(code, name);
                    t!(self.create_global_function_binding(self.global_env, name, reg!(src)));
                }
                Op::InitEvalGlobalFunction { src, name } => {
                    let name = self.name_of(code, name);
                    let env = self.global_env;
                    t!(self.create_global_function_binding_with(env, name, reg!(src), true));
                }
                Op::AnnexBGlobal { dst, name, create } => {
                    let name = self.name_of(code, name);
                    let global = self.global_env;
                    let object = self.intrinsics.global;
                    let definable = !self.has_lexical_declaration(global, name)
                        && t!(self.can_declare_global_var(object, name));
                    if definable && create {
                        t!(self.create_global_var_binding(global, name, false));
                    }
                    reg!(dst) = Value::boolean(definable);
                }
                Op::SetVar { src, name, hops } => {
                    let name = self.name_of(code, name);
                    let value = reg!(src);
                    let target = if hops == u16::MAX {
                        self.global_env
                    } else {
                        self.env_outer_n(env, hops)
                    };
                    t!(self.set_mutable_binding(target, name, value, false));
                }
                Op::InitName { src, name } => {
                    let name = self.name_of(code, name);
                    let value = reg!(src);
                    let global = self.global_env;
                    t!(self.initialize_binding(global, name, value));
                }
                Op::DeleteName { dst, name } => {
                    let name = self.name_of(code, name);
                    let reference = t!(self.resolve_binding(env, name, code.strict));
                    let deleted = match reference.base {
                        ReferenceBase::Environment(e) => t!(self.delete_binding(e, name)),
                        _ => true,
                    };
                    reg!(dst) = Value::boolean(deleted);
                }
                Op::PushWith { object } => {
                    let o = t!(self.to_object(reg!(object)));
                    env = t!(self.new_object_environment(o, true, Some(env)));
                    let frame = frame!();
                    frame.env = env;
                    frame.depth += 1;
                }
                Op::ResolveRef { dst, name } => {
                    let name = self.name_of(code, name);
                    let reference = t!(self.resolve_binding(env, name, code.strict));
                    reg!(dst) = match reference.base {
                        ReferenceBase::Environment(e) => Value::number(f64::from(e.0)),
                        _ => Value::UNDEFINED,
                    };
                }
                Op::ResolveCallName { dst, this, name } => {
                    let name = self.name_of(code, name);
                    let reference = t!(self.resolve_binding(env, name, code.strict));
                    reg!(dst) = t!(self.get_value(&reference));
                    reg!(this) = match reference.base {
                        ReferenceBase::Environment(e) => self.with_base_object(e),
                        _ => Value::UNDEFINED,
                    };
                }

                Op::GetProp { dst, object, key } => {
                    let (o, k) = (reg!(object), reg!(key));
                    reg!(dst) = match self.element_fast(o, k) {
                        Some(v) => v,
                        None => t!(self.get_property(o, k)),
                    };
                }
                Op::GetNamed { dst, object, site } => {
                    let o = reg!(object);
                    reg!(dst) = t!(self.get_named(code, site, o));
                }
                Op::SetProp { object, key, value } => {
                    let (o, k, v) = (reg!(object), reg!(key), reg!(value));
                    if !self.set_element_fast(o, k, v) {
                        t!(self.set_property(o, k, v, code.strict));
                    }
                }
                Op::SetNamed {
                    object,
                    site,
                    value,
                } => {
                    let (o, v) = (reg!(object), reg!(value));
                    t!(self.set_named(code, site, o, v));
                }
                Op::DeleteProp { dst, object, key } => {
                    let (o, k) = (reg!(object), reg!(key));
                    let o = t!(self.to_object(o));
                    let key = t!(self.to_property_key(k));
                    let deleted = t!(self.delete(o, key));
                    if !deleted && code.strict {
                        t!(self.type_error::<()>("cannot delete property"));
                    }
                    reg!(dst) = Value::boolean(deleted);
                }
                Op::DefineProp { object, key, value } => {
                    let (o, k, v) = (reg!(object), reg!(key), reg!(value));
                    let o = o.as_object().expect("literals are objects");
                    let key = t!(self.to_property_key(k));
                    t!(self.create_data_property_or_throw(o, key, v));
                }
                Op::DefineAccessor {
                    object,
                    key,
                    function,
                    setter,
                    enumerable,
                } => {
                    let (o, k, f) = (reg!(object), reg!(key), reg!(function));
                    let o = o.as_object().expect("literals are objects");
                    let key = t!(self.to_property_key(k));
                    let desc = PropertyDescriptor {
                        get: (!setter).then_some(f),
                        set: setter.then_some(f),
                        enumerable: Some(enumerable),
                        configurable: Some(true),
                        ..PropertyDescriptor::default()
                    };
                    t!(self.define_property_or_throw(o, key, desc));
                }
                Op::DefineMethod { object, key, value } => {
                    let (o, k, v) = (reg!(object), reg!(key), reg!(value));
                    let o = o.as_object().expect("class objects are objects");
                    let key = t!(self.to_property_key(k));
                    let desc = PropertyDescriptor::data_with(v, true, false, true);
                    t!(self.define_property_or_throw(o, key, desc));
                }
                Op::SetFunctionName {
                    function,
                    key,
                    prefix,
                } => {
                    let (f, k) = (reg!(function), reg!(key));
                    if let Some(f) = f.as_object() {
                        let prop_key = t!(self.to_property_key(k));
                        let mut units: Vec<u16> = Vec::new();
                        match prefix {
                            1 => units.extend("get ".encode_utf16()),
                            2 => units.extend("set ".encode_utf16()),
                            _ => {}
                        }
                        match prop_key {
                            PropertyKey::String(s) => {
                                t!(self.heap.flatten(s));
                                units.extend(self.heap.string(s).units());
                            }
                            PropertyKey::Index(i) => {
                                units.extend(i.to_string().encode_utf16());
                            }
                            PropertyKey::Symbol(sym) => {
                                if let Some(desc) = self.heap.symbol(sym).description {
                                    t!(self.heap.flatten(desc));
                                    units.push(u16::from(b'['));
                                    units.extend(self.heap.string(desc).units());
                                    units.push(u16::from(b']'));
                                }
                            }
                        }
                        let name_val = t!(self.string_from(JsStr::from_units(&units)));
                        let name_key = PropertyKey::String(self.names.name);
                        t!(self.define_property_or_throw(
                            f,
                            name_key,
                            PropertyDescriptor::data_with(name_val, false, false, true),
                        ));
                    }
                }
                Op::ClassSetup {
                    ctor,
                    heritage,
                    proto,
                    derived,
                } => {
                    let f = reg!(ctor).as_object().expect("a class constructor");
                    let heritage = reg!(heritage);
                    reg!(proto) =
                        Value::object(t!(self.class_setup(f, derived.then_some(heritage))));
                }
                Op::GetPrototypeOf { dst, src } => {
                    let Some(o) = reg!(src).as_object() else {
                        t!(self.type_error::<()>("value has no prototype"));
                        unreachable!("the error returned");
                    };
                    reg!(dst) = self.get_prototype_of(o)?.map_or(Value::NULL, Value::object);
                }
                Op::GetSuper {
                    dst,
                    object,
                    key,
                    this,
                } => {
                    let (home, k, this) = (reg!(object), reg!(key), reg!(this));
                    let Some(home) = home.as_object() else {
                        t!(self.type_error::<()>("super has no properties: the prototype is null"));
                        unreachable!("the error returned");
                    };
                    let key = t!(self.to_property_key(k));
                    reg!(dst) = t!(self.get_with_receiver(home, key, this));
                }
                Op::SetSuper {
                    object,
                    key,
                    value,
                    this,
                } => {
                    let (home, k, v, this) = (reg!(object), reg!(key), reg!(value), reg!(this));
                    let Some(home) = home.as_object() else {
                        t!(self.type_error::<()>("super has no properties: the prototype is null"));
                        unreachable!("the error returned");
                    };
                    let key = t!(self.to_property_key(k));
                    if !t!(self.set_with_receiver(home, key, v, this)) && code.strict {
                        t!(self.type_error::<()>(
                            "cannot assign to a read-only property through super"
                        ));
                    }
                }
                Op::SuperCall {
                    dst,
                    callee,
                    new_target,
                    args,
                    argc,
                } => {
                    t!(self.safepoint());
                    let (f, nt) = (reg!(callee), reg!(new_target));
                    let o = t!(self.super_constructor(f));
                    if let Some(behavior) = self.native_constructor(f) {
                        let target = nt.as_object().unwrap_or(o);
                        let at = base + usize::from(args);
                        reg!(dst) = t!(self.construct_native_at(
                            behavior,
                            f.as_object().expect("a constructor is an object"),
                            at,
                            usize::from(argc),
                            target
                        ));
                        continue;
                    }
                    let this = t!(self.construct_this(o, nt));
                    let top = self.vm.stack.len();
                    t!(self.push_closure_frame(
                        o,
                        this,
                        nt,
                        base + usize::from(args),
                        usize::from(argc),
                        dst,
                        true,
                        top
                    ));
                    let caller = self.vm.frames.len() - 2;
                    self.vm.frames[caller].pc = pc as u32;
                    return Ok(Flow::Switch);
                }
                Op::SuperCallSpread {
                    dst,
                    callee,
                    new_target,
                    array,
                } => {
                    t!(self.safepoint());
                    let (f, nt, array) = (reg!(callee), reg!(new_target), reg!(array));
                    let o = t!(self.super_constructor(f));
                    if let Some(behavior) = self.native_constructor(f) {
                        let target = nt.as_object().unwrap_or(o);
                        let args_at = self.vm.stack.len();
                        let argc = self.push_array_elements(array);
                        let ctor = f.as_object().expect("a constructor is an object");
                        let result =
                            self.construct_native_at(behavior, ctor, args_at, argc, target);
                        self.vm.stack.truncate(args_at);
                        reg!(dst) = t!(result);
                        continue;
                    }
                    let this = t!(self.construct_this(o, nt));
                    let args_at = self.vm.stack.len();
                    let argc = self.push_array_elements(array);
                    if let Err(e) =
                        self.push_closure_frame(o, this, nt, args_at, argc, dst, true, args_at)
                    {
                        self.vm.stack.truncate(args_at);
                        t!(Err(e));
                    }
                    let caller = self.vm.frames.len() - 2;
                    self.vm.frames[caller].pc = pc as u32;
                    return Ok(Flow::Switch);
                }
                Op::NewPrivateName { dst, name } => {
                    let description = self.name_of(code, name);
                    let symbol = t!(self.heap.alloc_private_name(description));
                    reg!(dst) = Value::symbol(symbol);
                }
                Op::PrivateGet { dst, object, key } => {
                    let (o, k) = (reg!(object), reg!(key));
                    let (o, name) = t!(self.private_operands(o, k));
                    reg!(dst) = t!(self.private_get(o, name));
                }
                Op::PrivateSet { object, key, value } => {
                    let (o, k, v) = (reg!(object), reg!(key), reg!(value));
                    let (o, name) = t!(self.private_operands(o, k));
                    t!(self.private_set(o, name, v));
                }
                Op::PrivateAdd { object, key, value } => {
                    let (o, k, v) = (reg!(object), reg!(key), reg!(value));
                    let (o, name) = t!(self.private_operands(o, k));
                    t!(self.private_add(o, name, v));
                }
                Op::PrivateHas { dst, object, key } => {
                    let (o, k) = (reg!(object), reg!(key));
                    let Some(o) = o.as_object() else {
                        t!(self.type_error::<()>(
                            "cannot use 'in' for a private name on a non-object"
                        ));
                        unreachable!("the error returned");
                    };
                    reg!(dst) = Value::boolean(self.has_brand(o, k));
                }
                Op::PrivateBrand { object, brand } => {
                    let (o, b) = (reg!(object), reg!(brand));
                    if !o.as_object().is_some_and(|o| self.has_brand(o, b)) {
                        t!(self.type_error::<()>(
                            "cannot use a private method on an object whose class did not declare it"
                        ));
                    }
                }
                Op::TypeError { message } => {
                    let message = self.name_of(code, message);
                    let text = self.heap.string(message).to_text();
                    t!(self.type_error::<()>(&text));
                }
                Op::ReferenceError { message } => {
                    let message = self.name_of(code, message);
                    let text = self.heap.string(message).to_text();
                    t!(Err(self.throw(ErrorKind::ReferenceError, &text)));
                }
                Op::GetSlotRaw { dst, hops, slot } => {
                    let scope = self.env_outer_n(env, hops);
                    reg!(dst) = self.env_slot(scope, slot);
                }
                Op::ThrowIfInit { src } => {
                    if reg!(src) != Value::UNINITIALIZED {
                        t!(Err(self.throw(
                            ErrorKind::ReferenceError,
                            "Super constructor may only be called once"
                        )));
                    }
                }
                Op::CallerRealm => {
                    let realm = self.vm.frames.last().expect("a running frame").caller_realm;
                    self.switch_realm(realm);
                }
                Op::DerivedResult { src } => {
                    let v = reg!(src);
                    if v != Value::UNDEFINED && v.as_object().is_none() {
                        t!(self.type_error::<()>(
                            "Derived constructors may only return an object or undefined"
                        ));
                    }
                }
                Op::NewObject { dst } => {
                    reg!(dst) = Value::object(t!(self.new_object()));
                }
                Op::NewArray { dst } => {
                    reg!(dst) = Value::object(t!(self.new_array()));
                }
                Op::ArrayPush { array, value } => {
                    let (a, v) = (reg!(array), reg!(value));
                    t!(self.array_push(a, v));
                }
                Op::ArrayHole { array } => {
                    let a = reg!(array).as_object().expect("literals are arrays");
                    let length = self.heap.object(a).length;
                    let key = PropertyKey::String(self.names.length);
                    t!(self.set(a, key, Value::number(f64::from(length) + 1.0), true));
                }
                Op::CopyProps {
                    target,
                    source,
                    excluded,
                    count,
                } => {
                    let (target, source) = (reg!(target), reg!(source));
                    let mut skip = Vec::with_capacity(usize::from(count));
                    for i in 0..count {
                        let k = reg!(excluded + i);
                        skip.push(t!(self.to_property_key(k)));
                    }
                    t!(self.copy_data_properties(target, source, &skip));
                }
                Op::Closure { dst, index } => {
                    let (this, running) = (frame!().this, frame!().function);
                    let f = t!(self.new_closure(code.functions[index as usize], env, this));
                    // An arrow function uses the `super` of its maker.
                    let home = running
                        .as_object()
                        .and_then(|o| self.heap.closure(o))
                        .map_or(Value::UNDEFINED, |c| c.home);
                    let arrow =
                        self.heap.code(code.functions[index as usize]).kind == FunctionKind::Arrow;
                    if arrow && home != Value::UNDEFINED {
                        if let Some(closure) = self.heap.closure_mut(f) {
                            closure.home = home;
                        }
                    }
                    reg!(dst) = Value::object(f);
                }
                Op::TemplateObject { dst, site } => {
                    let entry = &code.templates[site as usize];
                    let mut object = entry.object.get();
                    if object == Value::UNDEFINED {
                        let (first, count) = (entry.first as usize, entry.count as usize);
                        let cooked = &code.constants[first..first + count];
                        let raw = &code.constants[first + count..first + 2 * count];
                        object = Value::object(t!(self.template_object(cooked, raw)));
                        let code_id = self.vm.frames.last().expect("a running frame").code_id;
                        self.heap
                            .set_template_object(code_id, site as usize, object);
                    }
                    reg!(dst) = object;
                }
                Op::Home { dst } => {
                    let running = frame!().function;
                    reg!(dst) = running
                        .as_object()
                        .and_then(|o| self.heap.closure(o))
                        .map_or(Value::UNDEFINED, |c| c.home);
                }
                Op::SetHome { function, home } => {
                    let (f, home) = (reg!(function), reg!(home));
                    if let Some(closure) = f.as_object().and_then(|f| self.heap.closure_mut(f)) {
                        closure.home = home;
                    }
                }
                Op::Arguments { dst } => {
                    let frame = frame!();
                    let (at, n) = (frame.args_at as usize, frame.argc as usize);
                    let function = frame.function;
                    let args = self.vm.stack[at..at + n].to_vec();
                    let map = code.arguments_map.as_deref().map(|slots| (env, slots));
                    reg!(dst) = t!(self.new_arguments_object(&args, function, map));
                }
                Op::Rest { dst, from } => {
                    let frame = frame!();
                    let (at, n) = (frame.args_at as usize, frame.argc as usize);
                    let from = usize::from(from).min(n);
                    let args = self.vm.stack[at + from..at + n].to_vec();
                    reg!(dst) = Value::object(t!(self.create_array_from_list(&args)));
                }

                Op::Unary { op, dst, src } => {
                    let v = reg!(src);
                    reg!(dst) = match (op, v.as_number()) {
                        (UnOp::Neg, Some(n)) => Value::number(-n),
                        (UnOp::Inc, Some(n)) => {
                            self.quicken_at(code, pc - 1);
                            Value::number(n + 1.0)
                        }
                        (UnOp::Dec, Some(n)) => {
                            self.quicken_at(code, pc - 1);
                            Value::number(n - 1.0)
                        }
                        (UnOp::Plus | UnOp::ToNumeric, Some(_)) => v,
                        (UnOp::Not, _) => Value::boolean(!self.to_boolean(v)),
                        _ => t!(self.unary(op, v)),
                    };
                }
                Op::Binary { op, dst, a, b } => {
                    let (x, y) = (reg!(a), reg!(b));
                    reg!(dst) = match (x.as_number(), y.as_number()) {
                        (Some(x), Some(y)) if !matches!(op, BinOp::In | BinOp::Instanceof) => {
                            self.quicken_at(code, pc - 1);
                            number_binary(op, x, y)
                        }
                        _ => t!(self.binary(op, x, y)),
                    };
                }

                Op::BinaryInt { op, dst, a, value } => {
                    let x = reg!(a);
                    let y = f64::from(value);
                    reg!(dst) = match x.as_number() {
                        Some(x) => {
                            self.quicken_at(code, pc - 1);
                            number_binary(op, x, y)
                        }
                        None => t!(self.binary(op, x, Value::number(y))),
                    };
                }
                Op::Jump { target } => jump!(target),
                Op::JumpIfTrue { cond, target } => {
                    if self.truthy(reg!(cond)) {
                        jump!(target);
                    }
                }
                Op::JumpIfFalse { cond, target } => {
                    if !self.truthy(reg!(cond)) {
                        jump!(target);
                    }
                }
                Op::JumpUnless { op, a, b, target } => {
                    let (x, y) = (reg!(a), reg!(b));
                    let holds = match (x.as_number(), y.as_number()) {
                        (Some(x), Some(y)) => {
                            self.quicken_at(code, pc - 1);
                            number_compare(op, x, y)
                        }
                        _ => t!(self.binary(op, x, y)) == Value::TRUE,
                    };
                    if !holds {
                        jump!(target);
                    }
                }
                Op::JumpUnlessInt {
                    op,
                    a,
                    value,
                    target,
                } => {
                    let x = reg!(a);
                    let y = f64::from(value);
                    let holds = match x.as_number() {
                        Some(x) => {
                            self.quicken_at(code, pc - 1);
                            number_compare(op, x, y)
                        }
                        None => t!(self.binary(op, x, Value::number(y))) == Value::TRUE,
                    };
                    if !holds {
                        jump!(target);
                    }
                }
                Op::JumpIfNullish { src, target } => {
                    if reg!(src).is_nullish() {
                        jump!(target);
                    }
                }
                Op::JumpIfNotUndefined { src, target } => {
                    if reg!(src) != Value::UNDEFINED {
                        jump!(target);
                    }
                }
                Op::JumpIfStrictEq { a, b, target } => {
                    if self.is_strictly_equal(reg!(a), reg!(b)) {
                        jump!(target);
                    }
                }
                Op::JumpIfInt { a, value, target } => {
                    if reg!(a).as_number() == Some(f64::from(value)) {
                        jump!(target);
                    }
                }

                Op::Call {
                    dst,
                    callee,
                    this,
                    args,
                    argc,
                } => {
                    t!(self.safepoint());
                    let (f, this) = (reg!(callee), reg!(this));
                    let args_at = base + usize::from(args);
                    let argc = usize::from(argc);
                    match self.callee(f) {
                        Callee::Closure(o) => {
                            let top = self.vm.stack.len();
                            t!(self.push_closure_frame(
                                o,
                                this,
                                Value::UNDEFINED,
                                args_at,
                                argc,
                                dst,
                                false,
                                top
                            ));
                            let caller = self.vm.frames.len() - 2;
                            self.vm.frames[caller].pc = pc as u32;
                            return Ok(Flow::Switch);
                        }
                        Callee::Native(behavior, o) => {
                            self.vm.safe_site = true;
                            reg!(dst) = t!(self.call_native_at(behavior, o, this, args_at, argc));
                        }
                        Callee::NotCallable => {
                            t!(self.type_error::<()>("value is not a function"));
                        }
                    }
                }
                Op::CallIc {
                    dst,
                    callee,
                    argc,
                    site,
                } => {
                    t!(self.safepoint());
                    let (f, this) = (reg!(callee), reg!(callee - 1));
                    let args_at = base + usize::from(callee) + 1;
                    let argc = usize::from(argc);
                    let cell = &code.call_sites[usize::from(site)];
                    let entry = cell.get();
                    let hit = entry.kind != CallCacheKind::Empty
                        && f.as_object().is_some_and(|o| o.0 == entry.callee)
                        && self.call_epoch() == Some(entry.epoch);
                    if hit {
                        match entry.kind {
                            // The callee's realm is the running one and its
                            // `this` needs no coercion: exactly the frame
                            // `push_closure_frame` would push, without its
                            // lookups and checks.
                            CallCacheKind::Closure
                                if entry.realm == self.heap.realm
                                    && (entry.strict || this.as_object().is_some()) =>
                            {
                                let top = self.vm.stack.len();
                                t!(self.push_frame_for(
                                    CodeId(entry.code),
                                    EnvId(entry.env),
                                    this,
                                    f,
                                    Value::UNDEFINED,
                                    args_at,
                                    argc,
                                    dst,
                                    false,
                                    top
                                ));
                                let caller = self.vm.frames.len() - 2;
                                self.vm.frames[caller].pc = pc as u32;
                                return Ok(Flow::Switch);
                            }
                            CallCacheKind::Native => {
                                let behavior = entry.native.expect("a native entry has one");
                                let o = ObjectId(entry.callee);
                                self.vm.safe_site = true;
                                reg!(dst) =
                                    t!(self.call_native_at(behavior, o, this, args_at, argc));
                                continue;
                            }
                            _ => {}
                        }
                    } else {
                        self.fill_call_cache(cell, f);
                    }
                    match self.callee(f) {
                        Callee::Closure(o) => {
                            let top = self.vm.stack.len();
                            t!(self.push_closure_frame(
                                o,
                                this,
                                Value::UNDEFINED,
                                args_at,
                                argc,
                                dst,
                                false,
                                top
                            ));
                            let caller = self.vm.frames.len() - 2;
                            self.vm.frames[caller].pc = pc as u32;
                            return Ok(Flow::Switch);
                        }
                        Callee::Native(behavior, o) => {
                            self.vm.safe_site = true;
                            reg!(dst) = t!(self.call_native_at(behavior, o, this, args_at, argc));
                        }
                        Callee::NotCallable => {
                            t!(self.type_error::<()>("value is not a function"));
                        }
                    }
                }
                Op::DirectEval {
                    dst,
                    callee,
                    args,
                    argc,
                    var_hops,
                } => {
                    t!(self.safepoint());
                    let f = reg!(callee);
                    let args_at = base + usize::from(args);
                    let argc = usize::from(argc);
                    if f != Value::object(self.intrinsics.eval) {
                        // Not the intrinsic: an ordinary call.
                        let this = reg!(callee - 1);
                        match self.callee(f) {
                            Callee::Closure(o) => {
                                let top = self.vm.stack.len();
                                t!(self.push_closure_frame(
                                    o,
                                    this,
                                    Value::UNDEFINED,
                                    args_at,
                                    argc,
                                    dst,
                                    false,
                                    top
                                ));
                                let caller = self.vm.frames.len() - 2;
                                self.vm.frames[caller].pc = pc as u32;
                                return Ok(Flow::Switch);
                            }
                            Callee::Native(behavior, o) => {
                                reg!(dst) =
                                    t!(self.call_native_at(behavior, o, this, args_at, argc));
                            }
                            Callee::NotCallable => {
                                t!(self.type_error::<()>("value is not a function"));
                            }
                        }
                    } else {
                        let x = if argc == 0 {
                            Value::UNDEFINED
                        } else {
                            self.vm.stack[args_at]
                        };
                        match x.as_string() {
                            None => reg!(dst) = x,
                            Some(text) => {
                                let frame = self.vm.frames.last().expect("running");
                                let (this, function, new_target) =
                                    (frame.this, frame.function, frame.new_target);
                                let global = var_hops == EVAL_GLOBAL_VARS;
                                let in_parameters = !global && var_hops & EVAL_PARAMETERS != 0;
                                let forbid_arguments = !global && var_hops & EVAL_PARAM_ARGS != 0;
                                let var_hops = (!global)
                                    .then_some(var_hops & !(EVAL_PARAMETERS | EVAL_PARAM_ARGS));
                                let in_function = function != Value::UNDEFINED;
                                let code_id = t!(self.prepare_eval(
                                    text,
                                    env,
                                    var_hops,
                                    code.strict,
                                    in_function,
                                    in_parameters,
                                    forbid_arguments
                                ));
                                let top = self.vm.stack.len();
                                t!(self.push_frame_for(
                                    code_id, env, this, function, new_target, top, 0, dst, false,
                                    top
                                ));
                                let caller = self.vm.frames.len() - 2;
                                self.vm.frames[caller].pc = pc as u32;
                                return Ok(Flow::Switch);
                            }
                        }
                    }
                }
                Op::DirectEvalSpread {
                    dst,
                    callee,
                    array,
                    var_hops,
                } => {
                    t!(self.safepoint());
                    let (f, array) = (reg!(callee), reg!(array));
                    let args_at = self.vm.stack.len();
                    let argc = self.push_array_elements(array);
                    if f != Value::object(self.intrinsics.eval) {
                        let this = reg!(callee - 1);
                        match self.callee(f) {
                            Callee::Closure(o) => {
                                if let Err(e) = self.push_closure_frame(
                                    o,
                                    this,
                                    Value::UNDEFINED,
                                    args_at,
                                    argc,
                                    dst,
                                    false,
                                    args_at,
                                ) {
                                    self.vm.stack.truncate(args_at);
                                    t!(Err(e));
                                }
                                let caller = self.vm.frames.len() - 2;
                                self.vm.frames[caller].pc = pc as u32;
                                return Ok(Flow::Switch);
                            }
                            Callee::Native(behavior, o) => {
                                let result = self.call_native_at(behavior, o, this, args_at, argc);
                                self.vm.stack.truncate(args_at);
                                reg!(dst) = t!(result);
                            }
                            Callee::NotCallable => {
                                self.vm.stack.truncate(args_at);
                                t!(self.type_error::<()>("value is not a function"));
                            }
                        }
                    } else {
                        let x = if argc == 0 {
                            Value::UNDEFINED
                        } else {
                            self.vm.stack[args_at]
                        };
                        self.vm.stack.truncate(args_at);
                        match x.as_string() {
                            None => reg!(dst) = x,
                            Some(text) => {
                                let frame = self.vm.frames.last().expect("running");
                                let (this, function, new_target) =
                                    (frame.this, frame.function, frame.new_target);
                                let global = var_hops == EVAL_GLOBAL_VARS;
                                let in_parameters = !global && var_hops & EVAL_PARAMETERS != 0;
                                let forbid_arguments = !global && var_hops & EVAL_PARAM_ARGS != 0;
                                let var_hops = (!global)
                                    .then_some(var_hops & !(EVAL_PARAMETERS | EVAL_PARAM_ARGS));
                                let in_function = function != Value::UNDEFINED;
                                let code_id = t!(self.prepare_eval(
                                    text,
                                    env,
                                    var_hops,
                                    code.strict,
                                    in_function,
                                    in_parameters,
                                    forbid_arguments
                                ));
                                let top = self.vm.stack.len();
                                t!(self.push_frame_for(
                                    code_id, env, this, function, new_target, top, 0, dst, false,
                                    top
                                ));
                                let caller = self.vm.frames.len() - 2;
                                self.vm.frames[caller].pc = pc as u32;
                                return Ok(Flow::Switch);
                            }
                        }
                    }
                }
                Op::New {
                    dst,
                    callee,
                    args,
                    argc,
                } => {
                    t!(self.safepoint());
                    let f = reg!(callee);
                    if let Some(behavior) = self.native_constructor(f) {
                        let target = f.as_object().expect("a constructor is an object");
                        let at = base + usize::from(args);
                        reg!(dst) = t!(self.construct_native_at(
                            behavior,
                            f.as_object().expect("a constructor is an object"),
                            at,
                            usize::from(argc),
                            target
                        ));
                        continue;
                    }
                    let Callee::Closure(o) = self.callee(f) else {
                        t!(self.type_error::<()>("value is not a constructor"));
                        unreachable!("the error returned");
                    };
                    let this = t!(self.construct_this(o, f));
                    let top = self.vm.stack.len();
                    t!(self.push_closure_frame(
                        o,
                        this,
                        f,
                        base + usize::from(args),
                        usize::from(argc),
                        dst,
                        true,
                        top
                    ));
                    let caller = self.vm.frames.len() - 2;
                    self.vm.frames[caller].pc = pc as u32;
                    return Ok(Flow::Switch);
                }
                Op::CallSpread {
                    dst,
                    callee,
                    this,
                    array,
                } => {
                    t!(self.safepoint());
                    let (f, this, array) = (reg!(callee), reg!(this), reg!(array));
                    let args_at = self.vm.stack.len();
                    let argc = self.push_array_elements(array);
                    match self.callee(f) {
                        Callee::Closure(o) => {
                            if let Err(e) = self.push_closure_frame(
                                o,
                                this,
                                Value::UNDEFINED,
                                args_at,
                                argc,
                                dst,
                                false,
                                args_at,
                            ) {
                                self.vm.stack.truncate(args_at);
                                t!(Err(e));
                            }
                            let caller = self.vm.frames.len() - 2;
                            self.vm.frames[caller].pc = pc as u32;
                            return Ok(Flow::Switch);
                        }
                        Callee::Native(behavior, o) => {
                            let result = self.call_native_at(behavior, o, this, args_at, argc);
                            self.vm.stack.truncate(args_at);
                            reg!(dst) = t!(result);
                        }
                        Callee::NotCallable => {
                            self.vm.stack.truncate(args_at);
                            t!(self.type_error::<()>("value is not a function"));
                        }
                    }
                }
                Op::NewSpread { dst, callee, array } => {
                    t!(self.safepoint());
                    let (f, array) = (reg!(callee), reg!(array));
                    if let Some(behavior) = self.native_constructor(f) {
                        let target = f.as_object().expect("a constructor is an object");
                        let args_at = self.vm.stack.len();
                        let argc = self.push_array_elements(array);
                        let ctor = f.as_object().expect("a constructor is an object");
                        let result =
                            self.construct_native_at(behavior, ctor, args_at, argc, target);
                        self.vm.stack.truncate(args_at);
                        reg!(dst) = t!(result);
                        continue;
                    }
                    let Callee::Closure(o) = self.callee(f) else {
                        t!(self.type_error::<()>("value is not a constructor"));
                        unreachable!("the error returned");
                    };
                    let this = t!(self.construct_this(o, f));
                    let args_at = self.vm.stack.len();
                    let argc = self.push_array_elements(array);
                    if let Err(e) =
                        self.push_closure_frame(o, this, f, args_at, argc, dst, true, args_at)
                    {
                        self.vm.stack.truncate(args_at);
                        t!(Err(e));
                    }
                    let caller = self.vm.frames.len() - 2;
                    self.vm.frames[caller].pc = pc as u32;
                    return Ok(Flow::Switch);
                }
                Op::Return { src } => {
                    let mut value = reg!(src);
                    let state = frame!().generator;
                    if let Some(promise) = self.async_promise(state) {
                        // An async function settles its promise and
                        // returns it.
                        t!(crate::runtime::resolve_promise(self, promise, value));
                        self.complete_generator(state);
                        value = Value::object(promise);
                    }
                    let frame = self.vm.frames.pop().expect("a frame to return from");
                    self.vm.stack.truncate(frame.floor as usize);
                    if frame.construct && value.as_object().is_none() {
                        value = frame.this;
                    }
                    if self.vm.frames.len() == floor {
                        return Ok(Flow::Done(value));
                    }
                    let caller = self.vm.frames.last().expect("a caller above the floor");
                    let slot = caller.base as usize + usize::from(frame.ret);
                    self.vm.stack[slot] = value;
                    return Ok(Flow::Switch);
                }
                Op::Throw { src } => {
                    t!(Err(Abrupt::Throw(reg!(src))));
                }
                Op::AsyncStart => {
                    let state = t!(self.async_create(code));
                    frame!().generator = state;
                }
                Op::Await { src, dst, mode } => {
                    let value = reg!(src);
                    let state = frame!().generator;
                    let o = state.as_object().expect("await runs in an async function");
                    t!(crate::runtime::await_value(self, value, o));
                    // An async generator has no promise of its own: its
                    // driver settles the promises of its requests.
                    let promise = self
                        .async_promise(state)
                        .map_or(Value::UNDEFINED, Value::object);
                    let frame = self.vm.frames.pop().expect("an async frame");
                    let registers = &self.vm.stack[base..base + usize::from(code.registers)];
                    if let Some(Internal::Generator(g)) = self.heap.object_mut(o).internal_mut() {
                        g.registers.copy_from_slice(registers);
                        g.state = GeneratorState::Awaiting;
                        g.pc = pc as u32;
                        g.env = env;
                        g.depth = frame.depth;
                        g.resume = Some((dst, mode));
                    }
                    self.vm.stack.truncate(frame.floor as usize);
                    if frame.resumed {
                        self.vm.yielded = true;
                    }
                    if self.vm.frames.len() == floor {
                        return Ok(Flow::Done(promise));
                    }
                    let caller = self.vm.frames.last().expect("a caller above the floor");
                    let slot = caller.base as usize + usize::from(frame.ret);
                    self.vm.stack[slot] = promise;
                    return Ok(Flow::Switch);
                }
                Op::AsyncReject { src } => {
                    let reason = reg!(src);
                    let state = frame!().generator;
                    let promise = self.async_promise(state).expect("an async function");
                    crate::runtime::reject_promise(self, promise, reason);
                    self.complete_generator(state);
                    let frame = self.vm.frames.pop().expect("an async frame");
                    self.vm.stack.truncate(frame.floor as usize);
                    if self.vm.frames.len() == floor {
                        return Ok(Flow::Done(Value::object(promise)));
                    }
                    let caller = self.vm.frames.last().expect("a caller above the floor");
                    let slot = caller.base as usize + usize::from(frame.ret);
                    self.vm.stack[slot] = Value::object(promise);
                    return Ok(Flow::Switch);
                }
                Op::GeneratorStart => {
                    let generator = t!(self.generator_create(code, base, pc, env));
                    let frame = self.vm.frames.pop().expect("a generator frame");
                    self.vm.stack.truncate(frame.floor as usize);
                    if self.vm.frames.len() == floor {
                        return Ok(Flow::Done(generator));
                    }
                    let caller = self.vm.frames.last().expect("a caller above the floor");
                    let slot = caller.base as usize + usize::from(frame.ret);
                    self.vm.stack[slot] = generator;
                    return Ok(Flow::Switch);
                }
                Op::Yield {
                    src,
                    dst,
                    mode,
                    raw,
                } => {
                    let value = reg!(src);
                    let result = if raw {
                        value
                    } else {
                        t!(iterator_result(self, value, false))
                    };
                    let frame = self.vm.frames.pop().expect("a generator frame");
                    debug_assert_eq!(self.vm.frames.len(), floor, "generators resume in a run");
                    let o = frame
                        .generator
                        .as_object()
                        .expect("yield runs in a generator");
                    let registers = &self.vm.stack[base..base + usize::from(code.registers)];
                    if let Some(Internal::Generator(g)) = self.heap.object_mut(o).internal_mut() {
                        g.registers.copy_from_slice(registers);
                        g.state = GeneratorState::SuspendedYield;
                        g.pc = pc as u32;
                        g.env = env;
                        g.depth = frame.depth;
                        g.resume = Some((dst, mode));
                    }
                    self.vm.stack.truncate(frame.floor as usize);
                    self.vm.yielded = true;
                    return Ok(Flow::Done(result));
                }
                Op::Delegate {
                    dst,
                    iterator,
                    value,
                    mode,
                } => {
                    let (it, next) = (reg!(iterator), reg!(iterator + 1));
                    let (received, mode) = (reg!(value), reg!(mode));
                    reg!(dst) = t!(self.delegate_step(it, next, received, mode));
                }
                Op::GetIteratorObject { iterator, src } => {
                    let source = reg!(src);
                    let (it, next) = t!(self.get_iterator_object(source));
                    reg!(iterator) = it;
                    reg!(iterator + 1) = next;
                }
                Op::GetAsyncIterator { iterator, src } => {
                    let source = reg!(src);
                    let (it, next) = t!(self.get_async_iterator(source));
                    reg!(iterator) = it;
                    reg!(iterator + 1) = next;
                }
                Op::AsyncDelegate {
                    dst,
                    iterator,
                    value,
                    mode,
                    missing,
                } => {
                    let (it, next) = (reg!(iterator), reg!(iterator + 1));
                    let (received, mode) = (reg!(value), reg!(mode));
                    match t!(self.async_delegate_step(it, next, received, mode)) {
                        AsyncDelegated::Called(result) => reg!(dst) = result,
                        AsyncDelegated::NoReturn => jump!(missing),
                        AsyncDelegated::NoThrow(closing) => {
                            reg!(dst) = closing;
                            jump!(missing);
                        }
                    }
                }
                Op::RegExp {
                    dst,
                    pattern,
                    flags,
                } => {
                    let (pattern, flags) = (
                        code.constants[pattern as usize],
                        code.constants[flags as usize],
                    );
                    reg!(dst) = t!(crate::runtime::regexp_create_literal(self, pattern, flags));
                }
                Op::RequireObject { src } => {
                    if reg!(src).as_object().is_none() {
                        t!(self.type_error::<()>("iterator result is not an object"));
                    }
                }
                Op::NoThrowMethod => {
                    t!(self.type_error::<()>("the delegated iterator has no throw method"));
                }
                Op::AsyncIteratorReturn {
                    dst,
                    iterator,
                    missing,
                    silent,
                } => {
                    let it = reg!(iterator);
                    reg!(iterator) = Value::UNDEFINED;
                    match self.async_iterator_return(it) {
                        Ok(Some(result)) => reg!(dst) = result,
                        Ok(None) => jump!(missing),
                        Err(Abrupt::Throw(_)) if silent => jump!(missing),
                        Err(e) => t!(Err(e)),
                    }
                }

                Op::ForInStart { state, src } => {
                    let source = reg!(src);
                    let (object, keys) = t!(self.for_in_keys(source));
                    reg!(state) = object;
                    reg!(state + 1) = keys;
                    reg!(state + 2) = Value::number(0.0);
                }
                Op::ForInNext { dst, state, done } => {
                    let (object, keys, at) = (reg!(state), reg!(state + 1), reg!(state + 2));
                    let (key, next) = t!(self.for_in_next(object, keys, at));
                    reg!(state + 2) = next;
                    match key {
                        Some(key) => reg!(dst) = key,
                        None => jump!(done),
                    }
                }
                Op::GetIterator {
                    iterator,
                    next,
                    src,
                } => {
                    let source = reg!(src);
                    let (it, step) = t!(self.get_iterator(source));
                    reg!(iterator) = it;
                    reg!(next) = step;
                }
                Op::IteratorStep {
                    dst,
                    iterator,
                    next,
                    done,
                } => {
                    let (it, step) = (reg!(iterator), reg!(next));
                    if let Some(index) = step.as_number() {
                        // An array walked in place.
                        let array = it.as_object().expect("fast iteration is over an array");
                        if index < f64::from(self.heap.object(array).length) {
                            reg!(next) = Value::number(index + 1.0);
                            // Positions are below the array's `u32` length.
                            let key = PropertyKey::Index(index as u32);
                            reg!(dst) = match self.element_fast(it, Value::number(index)) {
                                Some(v) => v,
                                None => t!(self.get(array, key)),
                            };
                        } else {
                            reg!(iterator) = Value::UNDEFINED;
                            jump!(done);
                        }
                    } else {
                        let stepped = self.iterator_step(it, step);
                        if stepped.is_err() {
                            // The iterator is done: nothing closes it.
                            reg!(iterator) = Value::UNDEFINED;
                        }
                        match t!(stepped) {
                            Some(value) => reg!(dst) = value,
                            None => {
                                reg!(iterator) = Value::UNDEFINED;
                                jump!(done);
                            }
                        }
                    }
                }
                Op::IteratorClose { iterator, silent } => {
                    let (it, step) = (reg!(iterator), reg!(iterator + 1));
                    reg!(iterator) = Value::UNDEFINED;
                    if it != Value::UNDEFINED && step.as_number().is_none() {
                        match self.iterator_close(it) {
                            Ok(()) => {}
                            Err(Abrupt::Throw(_)) if silent => {}
                            Err(e) => t!(Err(e)),
                        }
                    }
                }
                Op::SetPrototype { object, value } => {
                    let (o, v) = (reg!(object), reg!(value));
                    let o = o.as_object().expect("literals are objects");
                    if let Some(proto) = v.as_object() {
                        self.set_prototype_of(o, Some(proto))?;
                    } else if v == Value::NULL {
                        self.set_prototype_of(o, None)?;
                    }
                }
                Op::Loop { target } => {
                    t!(self.safepoint());
                    jump!(target);
                    jit_reenter!();
                }
                Op::Nop => {}

                // ---- quickened ops (PERF-02) ---------------------------
                Op::AddNum { dst, a, b } => match (reg!(a).as_number(), reg!(b).as_number()) {
                    (Some(x), Some(y)) => reg!(dst) = number_binary(BinOp::Add, x, y),
                    _ => deopt!(),
                },
                Op::SubNum { dst, a, b } => match (reg!(a).as_number(), reg!(b).as_number()) {
                    (Some(x), Some(y)) => reg!(dst) = number_binary(BinOp::Sub, x, y),
                    _ => deopt!(),
                },
                Op::MulNum { dst, a, b } => match (reg!(a).as_number(), reg!(b).as_number()) {
                    (Some(x), Some(y)) => reg!(dst) = number_binary(BinOp::Mul, x, y),
                    _ => deopt!(),
                },
                Op::AddIntNum { dst, a, value } => match reg!(a).as_number() {
                    Some(x) => reg!(dst) = number_binary(BinOp::Add, x, f64::from(value)),
                    None => deopt!(),
                },
                Op::SubIntNum { dst, a, value } => match reg!(a).as_number() {
                    Some(x) => reg!(dst) = number_binary(BinOp::Sub, x, f64::from(value)),
                    None => deopt!(),
                },
                Op::BitAndIntNum { dst, a, value } => match reg!(a).as_number() {
                    Some(x) => reg!(dst) = number_binary(BinOp::BitAnd, x, f64::from(value)),
                    None => deopt!(),
                },
                Op::JumpUnlessLtNum { a, b, target } => {
                    match (reg!(a).as_number(), reg!(b).as_number()) {
                        (Some(x), Some(y)) if number_compare(BinOp::Lt, x, y) => {}
                        (Some(_), Some(_)) => jump!(target),
                        _ => deopt!(),
                    }
                }
                Op::JumpUnlessLtEqNum { a, b, target } => {
                    match (reg!(a).as_number(), reg!(b).as_number()) {
                        (Some(x), Some(y)) if number_compare(BinOp::LtEq, x, y) => {}
                        (Some(_), Some(_)) => jump!(target),
                        _ => deopt!(),
                    }
                }
                Op::JumpUnlessGtNum { a, b, target } => {
                    match (reg!(a).as_number(), reg!(b).as_number()) {
                        (Some(x), Some(y)) if number_compare(BinOp::Gt, x, y) => {}
                        (Some(_), Some(_)) => jump!(target),
                        _ => deopt!(),
                    }
                }
                Op::JumpUnlessGtEqNum { a, b, target } => {
                    match (reg!(a).as_number(), reg!(b).as_number()) {
                        (Some(x), Some(y)) if number_compare(BinOp::GtEq, x, y) => {}
                        (Some(_), Some(_)) => jump!(target),
                        _ => deopt!(),
                    }
                }
                Op::JumpUnlessIntLtNum { a, value, target } => match reg!(a).as_number() {
                    Some(x) if number_compare(BinOp::Lt, x, f64::from(value)) => {}
                    Some(_) => jump!(target),
                    None => deopt!(),
                },
                Op::JumpUnlessIntLtEqNum { a, value, target } => match reg!(a).as_number() {
                    Some(x) if number_compare(BinOp::LtEq, x, f64::from(value)) => {}
                    Some(_) => jump!(target),
                    None => deopt!(),
                },
                Op::JumpUnlessIntGtNum { a, value, target } => match reg!(a).as_number() {
                    Some(x) if number_compare(BinOp::Gt, x, f64::from(value)) => {}
                    Some(_) => jump!(target),
                    None => deopt!(),
                },
                Op::JumpUnlessIntGtEqNum { a, value, target } => match reg!(a).as_number() {
                    Some(x) if number_compare(BinOp::GtEq, x, f64::from(value)) => {}
                    Some(_) => jump!(target),
                    None => deopt!(),
                },
                Op::IncNum { dst, src } => match reg!(src).as_number() {
                    Some(n) => reg!(dst) = Value::number(n + 1.0),
                    None => deopt!(),
                },
                Op::DecNum { dst, src } => match reg!(src).as_number() {
                    Some(n) => reg!(dst) = Value::number(n - 1.0),
                    None => deopt!(),
                },

                // ---- superinstructions (PERF-02) -----------------------
                // Each runs its first op, steps over the second op (which
                // stays in place for jumps into it) and runs that, so a
                // throw from the second half is reported at the second op.
                Op::MoveGetNamed { dst, src, site } => {
                    let o = reg!(src);
                    reg!(dst) = o;
                    pc += 1;
                    reg!(dst) = t!(self.get_named(code, site, o));
                }
                Op::MoveMove {
                    dst,
                    src,
                    dst2,
                    src2,
                } => {
                    reg!(dst) = reg!(src);
                    reg!(dst2) = reg!(src2);
                    pc += 1;
                }
                Op::BinaryMove { op, dst, a, b, to } => {
                    let (x, y) = (reg!(a), reg!(b));
                    let value = match (x.as_number(), y.as_number()) {
                        (Some(x), Some(y)) if !matches!(op, BinOp::In | BinOp::Instanceof) => {
                            number_binary(op, x, y)
                        }
                        _ => t!(self.binary(op, x, y)),
                    };
                    reg!(dst) = value;
                    pc += 1;
                    reg!(to) = value;
                }
                Op::IntMove { dst, to, value } => {
                    let value = Value::number(f64::from(value));
                    reg!(dst) = value;
                    pc += 1;
                    reg!(to) = value;
                }
                Op::ConstMove { dst, to, index } => {
                    let value = code.constants[index as usize];
                    reg!(dst) = value;
                    pc += 1;
                    reg!(to) = value;
                }
                Op::IncLoop { dst, src, target } => {
                    let v = reg!(src);
                    reg!(dst) = match v.as_number() {
                        Some(n) => Value::number(n + 1.0),
                        None => t!(self.unary(UnOp::Inc, v)),
                    };
                    pc += 1;
                    t!(self.safepoint());
                    jump!(target);
                    jit_reenter!();
                }
                Op::Step { point } | Op::DebuggerStep { point } => {
                    if let (Some(_), Some(tables)) = (&self.debug, &code.debug) {
                        frame!().pc = pc as u32;
                        let point = point as usize;
                        let offset = tables.points[point].offset;
                        let previous = point
                            .checked_sub(1)
                            .map(|previous| tables.points[previous].offset);
                        let script = tables.script;
                        let depth = self.vm.frames.len();
                        let statement = matches!(op, Op::DebuggerStep { .. });
                        t!(self.debug_step(script, offset, previous, depth, statement));
                    }
                }
            }
        }
    }

    /// Call a native function with the `argc` values at `args_at` on the
    /// value stack.
    fn call_native_at(
        &mut self,
        behavior: NativeFn,
        f: ObjectId,
        this: Value,
        args_at: usize,
        argc: usize,
    ) -> JsResult<Value> {
        if argc <= INLINE_ARGS {
            let mut inline = [Value::UNDEFINED; INLINE_ARGS];
            inline[..argc].copy_from_slice(&self.vm.stack[args_at..args_at + argc]);
            self.call_native(behavior, f, this, &inline[..argc])
        } else {
            let args = self.vm.stack[args_at..args_at + argc].to_vec();
            self.call_native(behavior, f, this, &args)
        }
    }

    /// Push the elements of an argument array (built by the compiler, so
    /// dense and plain) onto the value stack; returns how many.
    fn push_array_elements(&mut self, array: Value) -> usize {
        let a = array.as_object().expect("spread arguments are an array");
        let elements = &self.heap.object(a).elements;
        let n = elements.len();
        self.vm.stack.extend(elements.iter().map(|&v| {
            if v == Value::UNINITIALIZED {
                Value::UNDEFINED
            } else {
                v
            }
        }));
        n
    }

    // ---- globals --------------------------------------------------------

    pub(super) fn get_global(&mut self, code: &FunctionCode, site: u16) -> JsResult<Value> {
        let site = &code.sites[usize::from(site)];
        let cache = site.cache.get();
        let global = self.intrinsics.global;
        match cache.kind {
            CacheKind::GlobalLexical => {
                let (value, _) = self.global_lexical(cache.slot);
                if value == Value::UNINITIALIZED {
                    return Err(self.tdz_error(site.name));
                }
                return Ok(value);
            }
            CacheKind::Own
                if cache.epoch == self.cache_epoch()
                    && self.heap.object(global).shape.0 == cache.shape =>
            {
                return Ok(self.heap.object(global).slots[cache.slot as usize]);
            }
            CacheKind::GlobalDictionary if cache.epoch == self.cache_epoch() => {
                if let Some(stored) = self.global_dictionary_entry(cache.slot, site.name, false) {
                    return Ok(stored);
                }
            }
            _ => {}
        }
        if let Some(slot) = self.global_lexical_slot(site.name) {
            site.cache.set(SiteCache {
                kind: CacheKind::GlobalLexical,
                slot,
                ..SiteCache::default()
            });
            let (value, _) = self.global_lexical(slot);
            if value == Value::UNINITIALIZED {
                return Err(self.tdz_error(site.name));
            }
            return Ok(value);
        }
        let key = PropertyKey::String(site.name);
        if let Some(slot) = self.own_data_slot(global, key, false) {
            let shape = self.heap.object(global).shape.0;
            if shape != 0 {
                site.cache.set(SiteCache {
                    kind: CacheKind::Own,
                    epoch: self.cache_epoch(),
                    shape,
                    slot,
                    ..SiteCache::default()
                });
            }
            return Ok(self.heap.object(global).slots[slot as usize]);
        }
        if let Some(slot) = self.global_dictionary_slot(site.name) {
            if let Some(value) = self.global_dictionary_entry(slot, site.name, false) {
                site.cache.set(SiteCache {
                    kind: CacheKind::GlobalDictionary,
                    epoch: self.cache_epoch(),
                    slot,
                    ..SiteCache::default()
                });
                return Ok(value);
            }
        }
        if !self.has_property(global, key)? {
            return Err(self.not_defined_error(site.name));
        }
        self.get(self.global_property_object(self.global_env), key)
    }

    pub(super) fn set_global(
        &mut self,
        code: &FunctionCode,
        site: u16,
        value: Value,
    ) -> JsResult<()> {
        // A write site only ever caches a mutable lexical binding or a
        // writable data property of a global object that is nobody's
        // prototype.
        let site = &code.sites[usize::from(site)];
        let cache = site.cache.get();
        let global = self.intrinsics.global;
        match cache.kind {
            CacheKind::GlobalLexical => {
                if self.global_lexical(cache.slot).0 == Value::UNINITIALIZED {
                    return Err(self.tdz_error(site.name));
                }
                self.set_global_lexical(cache.slot, value);
                return Ok(());
            }
            CacheKind::Own if cache.epoch == self.cache_epoch() => {
                let object = self.heap.object_mut(global);
                if object.shape.0 == cache.shape && !object.has_flag(FLAG_PROTOTYPE) {
                    object.slots[cache.slot as usize] = value;
                    return Ok(());
                }
            }
            CacheKind::GlobalDictionary
                if cache.epoch == self.cache_epoch()
                    && self.set_global_dictionary_entry(cache.slot, site.name, value) =>
            {
                return Ok(());
            }
            _ => {}
        }
        if let Some(slot) = self.global_lexical_slot(site.name) {
            let (current, flags) = self.global_lexical(slot);
            if current != Value::UNINITIALIZED && flags & BINDING_MUTABLE != 0 {
                site.cache.set(SiteCache {
                    kind: CacheKind::GlobalLexical,
                    slot,
                    ..SiteCache::default()
                });
                self.set_global_lexical(slot, value);
                return Ok(());
            }
        } else if let Some(slot) = self.own_data_slot(global, PropertyKey::String(site.name), true)
        {
            let object = self.heap.object(global);
            let shape = object.shape.0;
            if shape != 0 && !object.has_flag(FLAG_PROTOTYPE) {
                site.cache.set(SiteCache {
                    kind: CacheKind::Own,
                    epoch: self.cache_epoch(),
                    shape,
                    slot,
                    ..SiteCache::default()
                });
                self.heap.object_mut(global).slots[slot as usize] = value;
                return Ok(());
            }
        }
        if self.global_lexical_slot(site.name).is_none() {
            if let Some(slot) = self.global_dictionary_slot(site.name) {
                if self.set_global_dictionary_entry(slot, site.name, value) {
                    site.cache.set(SiteCache {
                        kind: CacheKind::GlobalDictionary,
                        epoch: self.cache_epoch(),
                        slot,
                        ..SiteCache::default()
                    });
                    return Ok(());
                }
            }
        }
        let env = self.global_env;
        let reference = self.resolve_binding(env, site.name, code.strict)?;
        self.put_value(&reference, value)
    }

    /// Where a dictionary-mode global object keeps `name`, if it does.
    /// Dictionary entries keep their position until the dictionary is
    /// compacted, and a cached position is rechecked on every use.
    fn global_dictionary_slot(&self, name: StringId) -> Option<u32> {
        let global = self.heap.object(self.intrinsics.global);
        if global.has_flag(crate::runtime::FLAG_EXOTIC) {
            return None;
        }
        global
            .dictionary()?
            .index
            .get(&PropertyKey::String(name))
            .copied()
    }

    /// The value of the global object's dictionary entry `slot` if it is
    /// still a data property called `name` (and writable, for a write).
    fn global_dictionary_entry(&self, slot: u32, name: StringId, writable: bool) -> Option<Value> {
        use crate::runtime::Attributes;
        let dictionary = self.heap.object(self.intrinsics.global).dictionary()?;
        let (key, stored) = dictionary.entries.get(slot as usize)?.as_ref()?;
        if *key != PropertyKey::String(name)
            || stored.attributes.is_accessor()
            || (writable && !stored.attributes.has(Attributes::WRITABLE))
        {
            return None;
        }
        Some(stored.first)
    }

    /// Write `value` to the global object's dictionary entry `slot` if
    /// [`Self::global_dictionary_entry`] accepts it for a write.
    fn set_global_dictionary_entry(&mut self, slot: u32, name: StringId, value: Value) -> bool {
        if self.global_dictionary_entry(slot, name, true).is_none() {
            return false;
        }
        let global = self.heap.object_mut(self.intrinsics.global);
        if global.has_flag(FLAG_PROTOTYPE) {
            return false;
        }
        let entry = global
            .extra_mut()
            .dictionary
            .as_mut()
            .and_then(|d| d.entries.get_mut(slot as usize))
            .and_then(Option::as_mut);
        match entry {
            Some((_, stored)) => {
                stored.first = value;
                true
            }
            None => false,
        }
    }

    fn check_global_declaration(&mut self, name: StringId, kind: u8) -> JsResult<()> {
        let env = self.global_env;
        let global = self.intrinsics.global;
        match kind {
            declare::VAR => {
                if !self.can_declare_global_var(global, name)? {
                    return self.type_error("cannot declare a global variable");
                }
            }
            declare::FUNCTION => {
                if !self.can_declare_global_function(global, name)? {
                    return self.type_error("cannot declare a global function");
                }
            }
            _ => {
                if self.has_lexical_declaration(env, name)
                    || self.has_var_declaration(env, name)
                    || self.has_restricted_global_property(env, name)?
                {
                    return Err(self.redeclaration(name));
                }
            }
        }
        Ok(())
    }

    fn declare_global(&mut self, name: StringId, kind: u8) -> JsResult<()> {
        let env = self.global_env;
        if kind == declare::VAR {
            return self.create_global_var_binding(env, name, false);
        }
        self.vm.lexical_generation = self.vm.lexical_generation.wrapping_add(1);
        if kind == declare::CONST {
            self.create_immutable_binding(env, name, true)
        } else {
            self.create_mutable_binding(env, name, false)
        }
    }

    fn redeclaration(&mut self, name: StringId) -> Abrupt {
        let text = format!("redeclaration of {}", self.heap.string(name).to_text());
        self.throw(ErrorKind::SyntaxError, &text)
    }

    // ---- properties -----------------------------------------------------

    /// The slot of an own data property kept in the object's shape (not a
    /// dictionary entry, an accessor, or an array's `length`).
    fn own_data_slot(&self, o: ObjectId, key: PropertyKey, writable: bool) -> Option<u32> {
        use crate::runtime::Attributes;
        let object = self.heap.object(o);
        if object.dictionary().is_some() {
            return None;
        }
        let slot = self.heap.shapes.lookup(object.shape, key)?;
        if slot.attributes.is_accessor() || (writable && !slot.attributes.has(Attributes::WRITABLE))
        {
            return None;
        }
        Some(slot.slot)
    }

    /// Whether a site may cache lookups of `name` on `o` by shape. Shape 0
    /// is shared by empty objects and every dictionary-mode object, and an
    /// array's `length` lives outside its shape, so neither is cached.
    fn cacheable(&self, o: ObjectId, name: StringId) -> bool {
        self.heap.object(o).shape.0 != 0 && name != self.names.length
    }

    pub(super) fn get_named(
        &mut self,
        code: &FunctionCode,
        site: u16,
        object: Value,
    ) -> JsResult<Value> {
        let site = &code.sites[usize::from(site)];
        let key = PropertyKey::String(site.name);
        let Some(o) = object.as_object() else {
            if !self.vm.fast_paths_off && site.name == self.names.length {
                if let Some(s) = object.as_string() {
                    return Ok(Value::number(self.heap.string(s).len() as f64));
                }
            }
            if object.is_nullish() {
                return Err(self.nullish_access(site.name));
            }
            return self.get_v(object, key);
        };
        let epoch = self.cache_epoch();
        let receiver = self.heap.object(o);
        if !self.vm.fast_paths_off
            && site.name == self.names.length
            && receiver.class == Class::Array
            && !receiver.has_flag(crate::runtime::FLAG_EXOTIC)
        {
            return Ok(Value::number(f64::from(receiver.length)));
        }
        let hit = self
            .site_probe(site, receiver.shape.0, receiver.proto_raw(), epoch)
            .or_else(|| {
                self.mega_probe(
                    site.name,
                    receiver.shape.0,
                    receiver.proto_raw(),
                    epoch,
                    false,
                )
            });
        if let Some(cache) = hit {
            match cache.kind {
                CacheKind::Own => return Ok(receiver.slots[cache.slot as usize]),
                CacheKind::Inherited => {
                    let holder = self.heap.object(ObjectId(cache.other));
                    return Ok(holder.slots[cache.slot as usize]);
                }
                _ => {}
            }
        }
        // A function's `prototype` slot can hold a not-yet-created marker
        // that only the full lookup understands.
        if !self.cacheable(o, site.name)
            || site.name == self.names.prototype
            || receiver.has_flag(crate::runtime::FLAG_EXOTIC)
        {
            return self.get(o, key);
        }
        let (shape, proto) = (receiver.shape.0, receiver.proto_raw());
        if let Some(slot) = self.own_data_slot(o, key, false) {
            let epoch = self.cache_epoch();
            self.site_fill(
                site,
                SiteCache {
                    kind: CacheKind::Own,
                    epoch,
                    shape,
                    slot,
                    ..SiteCache::default()
                },
                false,
            );
            return Ok(self.heap.object(o).slots[slot as usize]);
        }
        if self
            .heap
            .shapes
            .lookup(self.heap.object(o).shape, key)
            .is_none()
        {
            // Not an own property: look for a plain data property up the
            // chain. Every object on the chain is flagged as a prototype,
            // so any later change to one moves the cache epoch.
            let mut current = self.heap.object(o).proto();
            while let Some(holder) = current {
                if let Some(slot) = self.own_data_slot(holder, key, false) {
                    let epoch = self.cache_epoch();
                    self.site_fill(
                        site,
                        SiteCache {
                            kind: CacheKind::Inherited,
                            epoch,
                            shape,
                            slot,
                            other: holder.0,
                            proto,
                        },
                        false,
                    );
                    return Ok(self.heap.object(holder).slots[slot as usize]);
                }
                if self.chain_link_has(holder, key) {
                    break;
                }
                current = self.heap.object(holder).proto();
            }
        }
        self.get(o, key)
    }

    /// Whether a prototype-chain object has `key` in a form a cache cannot
    /// describe (a dictionary entry, an accessor, an array's `length`), or
    /// cannot be searched by shape at all.
    fn chain_link_has(&self, o: ObjectId, key: PropertyKey) -> bool {
        let object = self.heap.object(o);
        // An exotic object (a proxy, say) answers through its own methods.
        object.has_flag(crate::runtime::FLAG_EXOTIC)
            || object.dictionary().is_some()
            || self.heap.shapes.lookup(object.shape, key).is_some()
            || (object.class == Class::Array && key == PropertyKey::String(self.names.length))
    }

    pub(super) fn set_named(
        &mut self,
        code: &FunctionCode,
        site: u16,
        object: Value,
        value: Value,
    ) -> JsResult<()> {
        let site = &code.sites[usize::from(site)];
        let key = PropertyKey::String(site.name);
        let Some(o) = object.as_object() else {
            if object.is_nullish() {
                return Err(self.nullish_access(site.name));
            }
            return self.set_on_primitive(object, key, value, code.strict);
        };
        let epoch = self.cache_epoch();
        let receiver = self.heap.object(o);
        // A prototype's own writes go the slow way, which moves the epoch.
        let probe = if receiver.has_flag(FLAG_PROTOTYPE) {
            None
        } else {
            self.site_probe(site, receiver.shape.0, receiver.proto_raw(), epoch)
                .or_else(|| {
                    self.mega_probe(
                        site.name,
                        receiver.shape.0,
                        receiver.proto_raw(),
                        epoch,
                        true,
                    )
                })
        };
        if let Some(cache) = probe {
            let receiver = self.heap.object_mut(o);
            match cache.kind {
                CacheKind::Own => {
                    receiver.slots[cache.slot as usize] = value;
                    return Ok(());
                }
                CacheKind::Add
                    if receiver.has_flag(FLAG_EXTENSIBLE) && receiver.dictionary().is_none() =>
                {
                    receiver.shape = ShapeId(cache.other);
                    receiver.slots.push(value);
                    return Ok(self.heap.charge(8)?);
                }
                _ => {}
            }
        }
        let flags = self.heap.object(o).flags;
        if site.name == self.names.length
            || flags & (FLAG_PROTOTYPE | crate::runtime::FLAG_EXOTIC) != 0
        {
            return self.set(o, key, value, code.strict);
        }
        if let Some(slot) = self.own_data_slot(o, key, true) {
            let shape = self.heap.object(o).shape.0;
            if shape != 0 {
                self.site_fill(
                    site,
                    SiteCache {
                        kind: CacheKind::Own,
                        epoch,
                        shape,
                        slot,
                        ..SiteCache::default()
                    },
                    true,
                );
            }
            self.heap.object_mut(o).slots[slot as usize] = value;
            return Ok(());
        }
        // Remember a plain add: the receiver has no such property, nothing
        // on its chain has one either (so no setter or read-only property
        // intercepts), and the write moved it along one shape transition.
        let before = self.heap.object(o);
        let (shape, proto, slots) = (before.shape, before.proto_raw(), before.slots.len());
        let plain = before.dictionary().is_none()
            && self.heap.shapes.lookup(shape, key).is_none()
            && self.chain_lacks(before.proto(), key);
        self.set(o, key, value, code.strict)?;
        if plain {
            let after = self.heap.object(o);
            if after.dictionary().is_none()
                && after.slots.len() == slots + 1
                && after.shape != shape
                && self.cache_epoch() == epoch
            {
                self.site_fill(
                    site,
                    SiteCache {
                        kind: CacheKind::Add,
                        epoch,
                        shape: shape.0,
                        slot: slots as u32,
                        other: after.shape.0,
                        proto,
                    },
                    true,
                );
            }
        }
        Ok(())
    }

    /// Whether no object from `start` up the chain has `key` at all.
    fn chain_lacks(&self, start: Option<ObjectId>, key: PropertyKey) -> bool {
        let mut current = start;
        while let Some(o) = current {
            if self.chain_link_has(o, key) {
                return false;
            }
            current = self.heap.object(o).proto();
        }
        true
    }

    fn nullish_access(&mut self, name: StringId) -> Abrupt {
        let text = format!(
            "cannot access property {} of undefined or null",
            self.heap.string(name).to_text()
        );
        self.throw(ErrorKind::TypeError, &text)
    }

    /// A dense element read that needs no conversion.
    pub(super) fn element_fast(&self, object: Value, key: Value) -> Option<Value> {
        let o = object.as_object()?;
        let n = key.as_number()?;
        let i = n as usize;
        if i as f64 != n {
            return None;
        }
        self.heap
            .object(o)
            .elements
            .get(i)
            .copied()
            .filter(|v| *v != Value::UNINITIALIZED)
    }

    /// Overwrite an existing dense element (a writable data property by
    /// construction).
    pub(super) fn set_element_fast(&mut self, object: Value, key: Value, value: Value) -> bool {
        let (Some(o), Some(n)) = (object.as_object(), key.as_number()) else {
            return false;
        };
        let i = n as usize;
        if i as f64 != n {
            return false;
        }
        match self.heap.object_mut(o).elements.get_mut(i) {
            Some(slot) if *slot != Value::UNINITIALIZED => {
                *slot = value;
                true
            }
            _ => false,
        }
    }

    pub(super) fn get_property(&mut self, object: Value, key: Value) -> JsResult<Value> {
        if object.is_nullish() {
            return self.type_error("cannot access a property of undefined or null");
        }
        let key = self.to_property_key(key)?;
        self.get_v(object, key)
    }

    pub(super) fn set_property(
        &mut self,
        object: Value,
        key: Value,
        value: Value,
        strict: bool,
    ) -> JsResult<()> {
        if object.is_nullish() {
            return self.type_error("cannot set a property of undefined or null");
        }
        let key = self.to_property_key(key)?;
        match object.as_object() {
            Some(o) => self.set(o, key, value, strict),
            None => self.set_on_primitive(object, key, value, strict),
        }
    }

    fn set_on_primitive(
        &mut self,
        base: Value,
        key: PropertyKey,
        value: Value,
        strict: bool,
    ) -> JsResult<()> {
        let reference = Reference {
            base: ReferenceBase::Value(base),
            name: key,
            strict,
            this_value: None,
        };
        self.put_value(&reference, value)
    }

    fn array_push(&mut self, array: Value, value: Value) -> JsResult<()> {
        let a = array.as_object().expect("literals are arrays");
        let length = self.heap.object(a).length;
        self.create_data_property_or_throw(a, PropertyKey::Index(length), value)
    }

    /// `CopyDataProperties(target, source, excluded)`.
    fn copy_data_properties(
        &mut self,
        target: Value,
        source: Value,
        excluded: &[PropertyKey],
    ) -> JsResult<()> {
        if source.is_nullish() {
            return Ok(());
        }
        let target = target.as_object().expect("spread targets are objects");
        let from = self.to_object(source)?;
        for key in self.own_property_keys(from)? {
            if excluded.contains(&key) {
                continue;
            }
            let Some(desc) = self.get_own_property(from, key)? else {
                continue;
            };
            if desc.enumerable == Some(true) {
                let value = self.get(from, key)?;
                self.create_data_property_or_throw(target, key, value)?;
            }
        }
        Ok(())
    }

    /// The arguments object of a call (§10.4.4.6, §10.4.4.7): mapped to
    /// the parameters in `map` (the function's environment and the slot
    /// of each parameter) or unmapped.
    fn new_arguments_object(
        &mut self,
        args: &[Value],
        function: Value,
        map: Option<(EnvId, &[u16])>,
    ) -> JsResult<Value> {
        use crate::runtime::Object;
        let object = self.heap.alloc_object(Object::new(
            Class::Arguments,
            Some(self.intrinsics.object_prototype),
        ))?;
        for (i, &v) in args.iter().enumerate() {
            // Argument counts are bounded by the value stack limit.
            self.create_data_property_or_throw(object, PropertyKey::Index(i as u32), v)?;
        }
        let length_key = PropertyKey::String(self.names.length);
        self.define_property_or_throw(
            object,
            length_key,
            PropertyDescriptor::data_with(Value::number(args.len() as f64), true, false, true),
        )?;
        let iterator_key = PropertyKey::Symbol(self.symbols.iterator);
        let values = Value::object(self.intrinsics.array_values);
        self.define_property_or_throw(
            object,
            iterator_key,
            PropertyDescriptor::data_with(values, true, false, true),
        )?;
        let callee_key = self.heap.key("callee")?;
        let Some((env, slots)) = map else {
            // Unmapped: `callee` throws when touched.
            let thrower = Value::object(self.intrinsics.throw_type_error);
            self.define_property_or_throw(
                object,
                callee_key,
                PropertyDescriptor::accessor(thrower, thrower, false, false),
            )?;
            return Ok(Value::object(object));
        };
        self.define_property_or_throw(
            object,
            callee_key,
            PropertyDescriptor::data_with(function, true, false, true),
        )?;
        let mapped: Box<[Option<u16>]> = slots
            .iter()
            .take(args.len())
            .map(|&slot| (slot != UNMAPPED_PARAMETER).then_some(slot))
            .collect();
        if mapped.iter().any(Option::is_some) {
            self.heap
                .charge(std::mem::size_of::<crate::runtime::Extra>() + 4 * mapped.len())?;
            // Mapped indices are read through the exotic methods, so they
            // must not sit where the element fast paths look.
            self.make_sparse(object);
            let o = self.heap.object_mut(object);
            o.set_flag(crate::runtime::FLAG_EXOTIC, true);
            o.extra_mut().internal = Some(Internal::Arguments { env, slots: mapped });
        }
        Ok(Value::object(object))
    }

    // ---- iteration ------------------------------------------------------

    /// The object and the array of keys a for-in walks.
    fn for_in_keys(&mut self, source: Value) -> JsResult<(Value, Value)> {
        if source.is_nullish() {
            let empty = self.new_array()?;
            return Ok((Value::UNDEFINED, Value::object(empty)));
        }
        let object = self.to_object(source)?;
        // The usual case: nothing on the prototype chain is enumerable,
        // so the keys are the object's own and none can be shadowed.
        if !self.is_exotic(object) {
            let mut above = self.heap.object(object).proto();
            while let Some(o) = above {
                if !self.adds_no_for_in_keys(o) {
                    break;
                }
                above = self.heap.object(o).proto();
            }
            if above.is_none() {
                let mut keys = Vec::new();
                for key in self.ordinary_own_property_keys(object) {
                    if matches!(key, PropertyKey::Symbol(_)) {
                        continue;
                    }
                    let enumerable = self
                        .get_own_property(object, key)?
                        .is_some_and(|d| d.enumerable == Some(true));
                    if enumerable {
                        keys.push(self.key_to_value(key)?);
                    }
                }
                let keys = self.create_array_from_list(&keys)?;
                return Ok((Value::object(object), Value::object(keys)));
            }
        }
        let mut keys = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut current = Some(object);
        while let Some(o) = current {
            for key in self.own_property_keys(o)? {
                if matches!(key, PropertyKey::Symbol(_)) || !seen.insert(key) {
                    continue;
                }
                // A non-enumerable property still shadows one further up.
                let enumerable = self
                    .get_own_property(o, key)?
                    .is_some_and(|d| d.enumerable == Some(true));
                if enumerable {
                    keys.push(self.key_to_value(key)?);
                }
            }
            current = self.get_prototype_of(o)?;
        }
        let keys = self.create_array_from_list(&keys)?;
        Ok((Value::object(object), Value::object(keys)))
    }

    /// The next for-in key that is still a property of the object, and
    /// the position after it.
    fn for_in_next(
        &mut self,
        object: Value,
        keys: Value,
        at: Value,
    ) -> JsResult<(Option<Value>, Value)> {
        let keys = keys.as_object().expect("for-in keys are an array");
        let mut index = at.as_number().expect("for-in position is a number") as usize;
        loop {
            let Some(&key) = self.heap.object(keys).elements.get(index) else {
                return Ok((None, at));
            };
            index += 1;
            let object = object.as_object().expect("keys imply an object");
            let property = self.to_property_key(key)?;
            // Keys deleted during the walk are skipped (§14.7.5.9). A
            // proxy already answered for each key when the keys were
            // collected, and has no `has` trap to ask again.
            if self.is_exotic_proxy(object) || self.has_property(object, property)? {
                return Ok((Some(key), Value::number(index as f64)));
            }
        }
    }

    /// `GetIterator(source, sync)`: the iterator and its `next` method,
    /// or the array itself and position 0 when nothing could observe the
    /// difference.
    fn get_iterator(&mut self, source: Value) -> JsResult<(Value, Value)> {
        let key = PropertyKey::Symbol(self.symbols.iterator);
        let Some(method) = self.get_method(source, key)? else {
            return self.type_error("value is not iterable");
        };
        if method == Value::object(self.intrinsics.array_values)
            && source
                .as_object()
                .is_some_and(|o| self.heap.object(o).class == Class::Array)
            && self.array_iteration_is_pristine()?
        {
            return Ok((source, Value::number(0.0)));
        }
        let iterator = self.call(method, source, &[])?;
        let Some(object) = iterator.as_object() else {
            return self.type_error("iterator is not an object");
        };
        let next = self.get(object, PropertyKey::String(self.names.next))?;
        Ok((iterator, next))
    }

    // ---- generators -------------------------------------------------------

    /// `OrdinaryCreateFromConstructor(F, "%GeneratorPrototype%")` with the
    /// running frame (stopped at `pc`) suspended in it (§15.5.2).
    fn generator_create(
        &mut self,
        code: &FunctionCode,
        base: usize,
        pc: usize,
        env: EnvId,
    ) -> JsResult<Value> {
        let frame = self.vm.frames.last().expect("a generator frame");
        let (code_id, depth, this, function, new_target) = (
            frame.code_id,
            frame.depth,
            frame.this,
            frame.function,
            frame.new_target,
        );
        let f = function.as_object().expect("a generator runs a function");
        let prototype = self.get(f, PropertyKey::String(self.names.prototype))?;
        let prototype = prototype.as_object().unwrap_or(if code.is_async {
            self.intrinsics.async_generator_prototype
        } else {
            self.intrinsics.generator_prototype
        });
        let registers: Box<[Value]> =
            self.vm.stack[base..base + usize::from(code.registers)].into();
        self.heap.charge(
            std::mem::size_of::<crate::runtime::Extra>()
                + std::mem::size_of::<Generator>()
                + 8 * registers.len(),
        )?;
        let mut object = crate::runtime::Object::new(Class::Ordinary, Some(prototype));
        object.extra_mut().internal = Some(Internal::Generator(Box::new(Generator {
            state: GeneratorState::SuspendedStart,
            code: code_id,
            pc: pc as u32,
            env,
            depth,
            this,
            function,
            new_target,
            resume: None,
            promise: Value::UNDEFINED,
            registers,
            async_generator: code.is_async,
            queue: std::collections::VecDeque::new(),
        })));
        Ok(Value::object(self.heap.alloc_object(object)?))
    }

    /// `GeneratorResume` and `GeneratorResumeAbrupt` (§27.5.3.3-4) of a
    /// suspended generator: run it until it yields or finishes, and
    /// return the iterator result for the caller of `next`, `throw` or
    /// `return`.
    pub(crate) fn generator_resume(
        &mut self,
        o: ObjectId,
        mode: u8,
        value: Value,
    ) -> JsResult<Value> {
        // When the generator method that resumed this run was called from
        // a safe site at the collectable level, nothing on the Rust stack
        // holds unrooted values: the generator is rooted by its frame, and
        // the method's receiver and arguments by the caller's registers.
        // Then the body collects at its safe points, so a long-running
        // generator does not grow the heap unchecked.
        let collectable = self.resume_is_collectable();
        let (value, yielded) = self.resume_frame(o, mode, value, collectable)?;
        if yielded {
            Ok(value)
        } else {
            iterator_result(self, value, true)
        }
    }

    /// The cancellation token and the step budget, for a long native
    /// loop (the RegExp matcher) that polls them itself; it hands the
    /// budget back with [`Agent::set_steps_left`].
    pub(crate) fn poll_state(&self) -> (Option<CancellationToken>, Option<u64>) {
        (self.vm.cancel.clone(), self.vm.steps_left)
    }

    pub(crate) fn set_steps_left(&mut self, left: Option<u64>) {
        self.vm.steps_left = left;
    }

    /// Whether the body a generator method resumes may collect at its
    /// safe points: the method was called from a safe site at the
    /// collectable level (see [`Agent::generator_resume`]). Call it first
    /// thing in the method.
    pub(crate) fn resume_is_collectable(&mut self) -> bool {
        std::mem::take(&mut self.vm.native_from_safe_site)
            && self.vm.native_depth == self.vm.collect_floor + 1
    }

    /// Whether a built-in that loops may collect between iterations
    /// (TD-94): it was called from a safe site at the collectable level,
    /// so its receiver and arguments are rooted by the caller's registers
    /// and nothing else on the Rust stack holds a handle. Call it first
    /// thing in the built-in, before anything can run script.
    pub(crate) fn loop_collect(&mut self) -> LoopCollect {
        LoopCollect(self.resume_is_collectable())
    }

    /// An iteration boundary in a built-in's loop: collect if the heap
    /// asks for it, with `held` (the values the loop keeps in Rust
    /// locals: its result, a `ToObject` wrapper, its callback) rooted on
    /// the value stack meanwhile. A loop that may not collect does
    /// nothing here, as before.
    pub(crate) fn loop_safepoint(&mut self, gc: LoopCollect, held: &[Value]) -> JsResult<()> {
        if !gc.0 || !(self.should_collect() || self.heap.over_limit()) {
            return Ok(());
        }
        let at = self.vm.stack.len();
        self.reserve_stacks(held.len())?;
        self.vm.stack.extend_from_slice(held);
        let result = self.collect_at_safe_point();
        self.vm.stack.truncate(at);
        result
    }

    /// Perform a full garbage collection immediately if called from a
    /// collectable site (top-level host or direct bytecode call such as
    /// `$262.gc()`), or defer it to the next bytecode safe point when nested
    /// inside another native call that may hold unrooted handles.
    pub fn request_gc(&mut self) -> JsResult<()> {
        if self.vm.native_depth == self.vm.collect_floor || self.resume_is_collectable() {
            self.vm.gc_requested = false;
            self.collect_full_at_safe_point()?;
        } else {
            self.vm.gc_requested = true;
        }
        Ok(())
    }

    /// Run `f` with `value` held on the value stack, where the collector
    /// sees it.
    pub(crate) fn with_rooted<T>(&mut self, value: Value, f: impl FnOnce(&mut Self) -> T) -> T {
        let at = self.vm.stack.len();
        self.vm.stack.push(value);
        let result = f(self);
        self.vm.stack.truncate(at);
        result
    }

    /// Keep an indexed receiver and its supported names alive during
    /// prototype queries, which can call Proxy traps.
    pub(crate) fn with_rooted_names<T>(
        &mut self,
        receiver: ObjectId,
        names: &[crate::runtime::StringId],
        operation: impl FnOnce(&mut Self) -> JsResult<T>,
    ) -> JsResult<T> {
        if names.is_empty() {
            return operation(self);
        }
        let base = self.vm.stack.len();
        let extra = names.len().checked_add(1).ok_or(Abrupt::OutOfMemory)?;
        if base.saturating_add(extra) > self.vm.limits.max_stack_values {
            return Err(Abrupt::OutOfMemory);
        }
        self.vm
            .stack
            .try_reserve(extra)
            .map_err(|_| Abrupt::OutOfMemory)?;
        self.vm.stack.push(Value::object(receiver));
        self.vm
            .stack
            .extend(names.iter().copied().map(Value::string));
        let result = operation(self);
        self.vm.stack.truncate(base);
        result
    }

    /// Resume an async function suspended in `await` from a promise job
    /// at the host level: with the awaited value, or throwing it.
    pub(crate) fn async_resume(&mut self, o: ObjectId, throw: bool, value: Value) -> JsResult<()> {
        let collectable = self.vm.native_depth == self.vm.collect_floor;
        let (async_generator, state) = match self.heap.object(o).internal() {
            Some(Internal::Generator(g)) => (g.async_generator, g.state),
            _ => unreachable!("an awaiting function or generator"),
        };
        if !async_generator {
            return self
                .resume_frame(o, u8::from(throw), value, collectable)
                .map(drop);
        }
        if state == GeneratorState::AwaitingReturn {
            // The value of a `return(value)` request to a finished
            // generator has settled (the closures of
            // AsyncGeneratorAwaitReturn, §27.6.3.9).
            let completion = if throw { Err(value) } else { Ok(value) };
            self.async_generator_complete_step(o, completion, true)?;
            return self.async_generator_drain_queue(o);
        }
        self.async_generator_run(o, u8::from(throw), value, collectable)
    }

    /// Run an async generator's body for the request at the head of its
    /// queue (AsyncGeneratorResume, §27.6.3.6) until it awaits, yields
    /// with no other request waiting, or finishes. Each `yield` settles
    /// the head request and serves the next one without suspending
    /// (AsyncGeneratorYield, §27.6.3.8); the end settles the rest.
    pub(crate) fn async_generator_run(
        &mut self,
        o: ObjectId,
        mut mode: u8,
        mut value: Value,
        collectable: bool,
    ) -> JsResult<()> {
        loop {
            match self.resume_frame(o, mode, value, collectable) {
                Ok((result, true)) => {
                    let g = generator_mut(self, o);
                    if g.state == GeneratorState::Awaiting {
                        return Ok(());
                    }
                    // Executing while the request settles: a `next` from
                    // a `then` getter only queues.
                    g.state = GeneratorState::Executing;
                    let request = g.queue.pop_front().expect("a request being served");
                    crate::runtime::resolve_promise(self, request.promise, result)?;
                    let g = generator_mut(self, o);
                    match g.queue.front() {
                        Some(next) => (mode, value) = (next.mode, next.value),
                        None => {
                            g.state = GeneratorState::SuspendedYield;
                            return Ok(());
                        }
                    }
                }
                Ok((result, false)) => {
                    self.async_generator_complete_step(o, Ok(result), true)?;
                    return self.async_generator_drain_queue(o);
                }
                Err(Abrupt::Throw(error)) => {
                    self.async_generator_complete_step(o, Err(error), true)?;
                    return self.async_generator_drain_queue(o);
                }
                Err(other) => return Err(other),
            }
        }
    }

    /// Mark a generator finished and drop what its frame held. An async
    /// generator stays `AwaitingReturn` (draining its queue) until its
    /// queue is empty.
    pub(crate) fn finish_generator(&mut self, o: ObjectId) {
        let g = generator_mut(self, o);
        g.state = if g.async_generator {
            GeneratorState::AwaitingReturn
        } else {
            GeneratorState::Completed
        };
        g.registers = Box::new([]);
        g.this = Value::UNDEFINED;
        g.new_target = Value::UNDEFINED;
    }

    /// AsyncGeneratorCompleteStep (§27.6.3.4): settle the head request
    /// with a value (as `{value, done}`) or an error.
    pub(crate) fn async_generator_complete_step(
        &mut self,
        o: ObjectId,
        completion: Result<Value, Value>,
        done: bool,
    ) -> JsResult<()> {
        let g = generator_mut(self, o);
        // Settling runs script (a `then` getter on the result): the
        // generator counts as busy meanwhile, so new requests only queue.
        if g.state == GeneratorState::Completed {
            g.state = GeneratorState::AwaitingReturn;
        }
        let request = g.queue.pop_front().expect("a request to complete");
        match completion {
            Ok(value) => {
                let result = iterator_result(self, value, done)?;
                crate::runtime::resolve_promise(self, request.promise, result)
            }
            Err(error) => {
                crate::runtime::reject_promise(self, request.promise, error);
                Ok(())
            }
        }
    }

    /// AsyncGeneratorDrainQueue (§27.6.3.10) of a finished generator:
    /// `next` requests get `{undefined, done: true}`, `throw` requests
    /// their error, and a `return` request waits for its value.
    pub(crate) fn async_generator_drain_queue(&mut self, o: ObjectId) -> JsResult<()> {
        loop {
            let g = generator_mut(self, o);
            let Some(request) = g.queue.front().copied() else {
                g.state = GeneratorState::Completed;
                return Ok(());
            };
            g.state = GeneratorState::AwaitingReturn;
            match request.mode {
                crate::runtime::RESUME_RETURN => return self.async_generator_await_return(o),
                crate::runtime::RESUME_THROW => {
                    self.async_generator_complete_step(o, Err(request.value), true)?;
                }
                _ => self.async_generator_complete_step(o, Ok(Value::UNDEFINED), true)?,
            }
        }
    }

    /// AsyncGeneratorAwaitReturn (§27.6.3.9): await the value of the
    /// `return` request at the head of a finished generator's queue; the
    /// reaction comes back through [`Agent::async_resume`].
    pub(crate) fn async_generator_await_return(&mut self, o: ObjectId) -> JsResult<()> {
        let g = generator_mut(self, o);
        g.state = GeneratorState::AwaitingReturn;
        let value = g.queue.front().expect("a return request").value;
        match crate::runtime::await_value(self, value, o) {
            Ok(()) => Ok(()),
            Err(Abrupt::Throw(error)) => {
                self.async_generator_complete_step(o, Err(error), true)?;
                self.async_generator_drain_queue(o)
            }
            Err(other) => Err(other),
        }
    }

    /// `GetIterator(value, async)` (§7.4.3): `@@asyncIterator`, or the
    /// sync iterator wrapped by CreateAsyncFromSyncIterator (§27.1.6.1).
    pub(crate) fn get_async_iterator(&mut self, source: Value) -> JsResult<(Value, Value)> {
        let key = PropertyKey::Symbol(self.symbols.async_iterator);
        let iterator = match self.get_method(source, key)? {
            Some(method) => self.call(method, source, &[])?,
            None => {
                let (iterator, next) = self.get_iterator_object(source)?;
                crate::runtime::create_async_from_sync_iterator(self, iterator, next)?
            }
        };
        let Some(object) = iterator.as_object() else {
            return self.type_error("async iterator is not an object");
        };
        let next = self.get(object, PropertyKey::String(self.names.next))?;
        Ok((iterator, next))
    }

    /// One call of `yield*` in an async generator (§15.5.5 step 7 with
    /// generatorKind async), before the result is awaited.
    fn async_delegate_step(
        &mut self,
        iterator: Value,
        next: Value,
        received: Value,
        mode: Value,
    ) -> JsResult<AsyncDelegated> {
        let mode = mode.as_number().unwrap_or(0.0);
        if mode == 0.0 {
            self.vm.safe_site = true;
            let result = self.call(next, iterator, &[received]);
            self.vm.safe_site = false;
            return result.map(AsyncDelegated::Called);
        }
        let name = if mode == 1.0 { "throw" } else { "return" };
        let key = self.heap.key(name)?;
        match self.get_method(iterator, key)? {
            Some(method) => {
                // `method` is unrooted, but nothing uses it after the call.
                self.vm.safe_site = true;
                let result = self.call(method, iterator, &[received]);
                self.vm.safe_site = false;
                result.map(AsyncDelegated::Called)
            }
            None if mode == 1.0 => {
                // The protocol is broken: close the inner iterator (its
                // result is awaited by the caller), then report it.
                match self.async_iterator_return(iterator)? {
                    Some(result) => Ok(AsyncDelegated::NoThrow(result)),
                    None => self.type_error("the delegated iterator has no throw method"),
                }
            }
            None => Ok(AsyncDelegated::NoReturn),
        }
    }

    /// `iterator.return()` for AsyncIteratorClose, unawaited; `None` when
    /// there is no iterator or no `return` method.
    fn async_iterator_return(&mut self, iterator: Value) -> JsResult<Option<Value>> {
        if iterator == Value::UNDEFINED {
            return Ok(None);
        }
        let key = PropertyKey::String(self.names.return_);
        let Some(method) = self.get_method(iterator, key)? else {
            return Ok(None);
        };
        self.call(method, iterator, &[]).map(Some)
    }

    /// Run the suspended frame of `o` until it yields, awaits or finishes;
    /// returns the value that ended the run and whether it was a `yield`
    /// or `await` (the frame is suspended again) rather than the end.
    fn resume_frame(
        &mut self,
        o: ObjectId,
        mode: u8,
        value: Value,
        collectable: bool,
    ) -> JsResult<(Value, bool)> {
        self.enter_nested_run()?;
        let Some(Internal::Generator(g)) = self.heap.object_mut(o).internal_mut() else {
            unreachable!("the caller validated the generator");
        };
        let (code_id, pc, env, depth, this, function, new_target, resume) = (
            g.code,
            g.pc,
            g.env,
            g.depth,
            g.this,
            g.function,
            g.new_target,
            g.resume,
        );
        let floor = self.vm.frames.len();
        let base = self.vm.stack.len();
        let count = g.registers.len();
        if floor >= self.vm.limits.max_frames || base + count > self.vm.limits.max_stack_values {
            return Err(self.throw(ErrorKind::RangeError, "Maximum call stack size exceeded"));
        }
        self.reserve_stacks(count)?;
        let Some(Internal::Generator(g)) = self.heap.object_mut(o).internal_mut() else {
            unreachable!("checked above");
        };
        g.state = GeneratorState::Executing;
        self.vm.stack.extend_from_slice(&g.registers);
        if let Some((dst, mode_reg)) = resume {
            self.vm.stack[base + usize::from(dst)] = value;
            self.vm.stack[base + usize::from(mode_reg)] = Value::number(f64::from(mode));
        }
        let code = Rc::clone(self.heap.code(code_id));
        let realm = self.frame_realm(function);
        // The stack limit keeps every index within `u32`.
        self.vm.frames.push(Frame {
            code,
            code_id,
            pc,
            base: base as u32,
            floor: base as u32,
            args_at: base as u32,
            argc: 0,
            env,
            depth,
            ret: 0,
            construct: false,
            this,
            function,
            new_target,
            generator: Value::object(o),
            resumed: true,
            realm,
            caller_realm: self.heap.realm,
        });
        let outer_floor = self.vm.collect_floor;
        self.vm.native_depth += 1;
        if collectable {
            self.vm.collect_floor = self.vm.native_depth;
        }
        let result = self.run(floor);
        self.vm.native_depth -= 1;
        self.vm.collect_floor = outer_floor;
        let yielded = std::mem::take(&mut self.vm.yielded);
        if !(yielded && result.is_ok()) {
            self.finish_generator(o);
        }
        result.map(|v| (v, yielded))
    }

    /// The promise of the async function whose state object is
    /// `generator`, if it is one.
    fn async_promise(&self, generator: Value) -> Option<ObjectId> {
        let o = generator.as_object()?;
        match self.heap.object(o).internal() {
            Some(Internal::Generator(g)) => g.promise.as_object(),
            _ => None,
        }
    }

    fn complete_generator(&mut self, generator: Value) {
        if let Some(o) = generator.as_object() {
            if let Some(Internal::Generator(g)) = self.heap.object_mut(o).internal_mut() {
                g.state = GeneratorState::Completed;
                g.registers = Box::new([]);
            }
        }
    }

    /// Start an async function (§27.7.5.1): its promise and a state
    /// object to suspend the frame in at each `await`.
    fn async_create(&mut self, code: &FunctionCode) -> JsResult<Value> {
        let promise = crate::runtime::new_intrinsic_promise(self)?;
        let frame = self.vm.frames.last().expect("an async frame");
        let (code_id, env, this, function, new_target) = (
            frame.code_id,
            frame.env,
            frame.this,
            frame.function,
            frame.new_target,
        );
        let count = usize::from(code.registers);
        self.heap.charge(
            std::mem::size_of::<crate::runtime::Extra>()
                + std::mem::size_of::<Generator>()
                + 8 * count,
        )?;
        let mut object = crate::runtime::Object::new(Class::Ordinary, None);
        object.extra_mut().internal = Some(Internal::Generator(Box::new(Generator {
            state: GeneratorState::Executing,
            code: code_id,
            pc: 0,
            env,
            depth: 0,
            this,
            function,
            new_target,
            resume: None,
            promise: Value::object(promise),
            registers: vec![Value::UNDEFINED; count].into_boxed_slice(),
            async_generator: false,
            queue: std::collections::VecDeque::new(),
        })));
        Ok(Value::object(self.heap.alloc_object(object)?))
    }

    /// `GetIterator(value, sync)` as a real iterator record.
    fn get_iterator_object(&mut self, source: Value) -> JsResult<(Value, Value)> {
        let key = PropertyKey::Symbol(self.symbols.iterator);
        let Some(method) = self.get_method(source, key)? else {
            return self.type_error("value is not iterable");
        };
        let iterator = self.call(method, source, &[])?;
        let Some(object) = iterator.as_object() else {
            return self.type_error("iterator is not an object");
        };
        let next = self.get(object, PropertyKey::String(self.names.next))?;
        Ok((iterator, next))
    }

    /// One step of `yield*` (§15.5.5 step 7): pass `received` on by
    /// `mode` and return the inner result object.
    fn delegate_step(
        &mut self,
        iterator: Value,
        next: Value,
        received: Value,
        mode: Value,
    ) -> JsResult<Value> {
        let mode = mode.as_number().unwrap_or(0.0);
        let result = if mode == 0.0 {
            self.vm.safe_site = true;
            let result = self.call(next, iterator, &[received]);
            self.vm.safe_site = false;
            result?
        } else {
            let name = if mode == 1.0 { "throw" } else { "return" };
            let key = self.heap.key(name)?;
            match self.get_method(iterator, key)? {
                Some(method) => {
                    // `method` is unrooted, but nothing uses it after the call.
                    self.vm.safe_site = true;
                    let result = self.call(method, iterator, &[received]);
                    self.vm.safe_site = false;
                    result?
                }
                None if mode == 1.0 => {
                    // The protocol is broken: close the inner iterator,
                    // then report it.
                    self.iterator_close(iterator)?;
                    return self.type_error("the delegated iterator has no throw method");
                }
                None => return iterator_result(self, received, true),
            }
        };
        if result.as_object().is_none() {
            return self.type_error("iterator result is not an object");
        }
        Ok(result)
    }

    /// Whether `%ArrayIteratorPrototype%` still has its own `next` and no
    /// `return`, so walking an array by index is unobservable.
    fn array_iteration_is_pristine(&mut self) -> JsResult<bool> {
        let prototype = self.intrinsics.array_iterator_prototype;
        let next = self.get(prototype, PropertyKey::String(self.names.next))?;
        if next != Value::object(self.intrinsics.array_iterator_next) {
            return Ok(false);
        }
        let close = self.get(prototype, PropertyKey::String(self.names.return_))?;
        Ok(close == Value::UNDEFINED)
    }

    /// `IteratorStepValue`: the next value, or `None` when done.
    fn iterator_step(&mut self, iterator: Value, next: Value) -> JsResult<Option<Value>> {
        self.vm.safe_site = true;
        let result = self.call(next, iterator, &[]);
        self.vm.safe_site = false;
        let result = result?;
        let Some(result) = result.as_object() else {
            return self.type_error("iterator result is not an object");
        };
        let done = self.get(result, PropertyKey::String(self.names.done))?;
        if self.to_boolean(done) {
            return Ok(None);
        }
        self.get(result, PropertyKey::String(self.names.value))
            .map(Some)
    }

    /// `IteratorClose` for a normal completion.
    fn iterator_close(&mut self, iterator: Value) -> JsResult<()> {
        let key = PropertyKey::String(self.names.return_);
        let Some(method) = self.get_method(iterator, key)? else {
            return Ok(());
        };
        let result = self.call(method, iterator, &[])?;
        if result.as_object().is_none() {
            return self.type_error("iterator result is not an object");
        }
        Ok(())
    }

    // ---- operators ------------------------------------------------------

    /// `ToBoolean`, with the Boolean case inline.
    #[inline]
    pub(super) fn truthy(&self, value: Value) -> bool {
        if value == Value::TRUE {
            true
        } else if value == Value::FALSE {
            false
        } else {
            self.to_boolean(value)
        }
    }

    fn type_of_value(&mut self, value: Value) -> JsResult<Value> {
        let text = self.type_of(value);
        Ok(Value::string(self.heap.intern_str(text)?))
    }

    pub(super) fn unary(&mut self, op: UnOp, v: Value) -> JsResult<Value> {
        use crate::runtime::Numeric;
        Ok(match op {
            UnOp::Not => Value::boolean(!self.to_boolean(v)),
            UnOp::Typeof => self.type_of_value(v)?,
            UnOp::Plus => Value::number(self.to_number(v)?),
            UnOp::ToPropertyKey => {
                let key = self.to_property_key(v)?;
                self.key_to_value(key)?
            }
            UnOp::ToString => Value::string(self.to_string(v)?),
            UnOp::ToObject => Value::object(self.to_object(v)?),
            UnOp::BitNot => match self.to_numeric(v)? {
                Numeric::Number(n) => Value::number(f64::from(!crate::runtime::to_int32(n))),
                Numeric::BigInt(b) => self.bigint_unary(BigIntUnary::Not, &b)?,
            },
            UnOp::ToNumeric => match self.to_numeric(v)? {
                Numeric::Number(n) => Value::number(n),
                Numeric::BigInt(b) => Value::bigint(self.heap.alloc_bigint(b)?),
            },
            UnOp::Neg | UnOp::Inc | UnOp::Dec => match self.to_numeric(v)? {
                Numeric::Number(n) => Value::number(match op {
                    UnOp::Neg => -n,
                    UnOp::Inc => n + 1.0,
                    _ => n - 1.0,
                }),
                Numeric::BigInt(b) => {
                    let op = match op {
                        UnOp::Neg => BigIntUnary::Neg,
                        UnOp::Inc => BigIntUnary::Inc,
                        _ => BigIntUnary::Dec,
                    };
                    self.bigint_unary(op, &b)?
                }
            },
        })
    }

    pub(super) fn binary(&mut self, op: BinOp, x: Value, y: Value) -> JsResult<Value> {
        Ok(match op {
            BinOp::StrictEq => Value::boolean(self.is_strictly_equal(x, y)),
            BinOp::StrictNotEq => Value::boolean(!self.is_strictly_equal(x, y)),
            BinOp::Eq => Value::boolean(self.is_loosely_equal(x, y)?),
            BinOp::NotEq => Value::boolean(!self.is_loosely_equal(x, y)?),
            BinOp::Lt => Value::boolean(self.is_less_than(x, y, true)? == Some(true)),
            BinOp::Gt => Value::boolean(self.is_less_than(y, x, false)? == Some(true)),
            BinOp::LtEq => Value::boolean(self.is_less_than(y, x, false)? == Some(false)),
            BinOp::GtEq => Value::boolean(self.is_less_than(x, y, true)? == Some(false)),
            BinOp::In => {
                let Some(o) = y.as_object() else {
                    return self.type_error("right side of 'in' is not an object");
                };
                let key = self.to_property_key(x)?;
                Value::boolean(self.has_property(o, key)?)
            }
            BinOp::Instanceof => Value::boolean(self.instance_of(x, y)?),
            BinOp::Add => {
                let a = self.to_primitive(x, None)?;
                let b = self.to_primitive(y, None)?;
                if a.as_string().is_some() || b.as_string().is_some() {
                    let a = self.to_string(a)?;
                    let b = self.to_string(b)?;
                    return Ok(Value::string(self.heap.concat(a, b)?));
                }
                let a = self.to_numeric(a)?;
                let b = self.to_numeric(b)?;
                match same_numeric_types(self, a, b)? {
                    SameNumeric::Numbers(a, b) => Value::number(a + b),
                    SameNumeric::BigInts(a, b) => self.bigint_binary(BigIntBinary::Add, &a, &b)?,
                }
            }
            _ => {
                let a = self.to_numeric(x)?;
                let b = self.to_numeric(y)?;
                match same_numeric_types(self, a, b)? {
                    SameNumeric::Numbers(a, b) => number_binary(op, a, b),
                    SameNumeric::BigInts(a, b) => {
                        let op = match op {
                            BinOp::Sub => BigIntBinary::Sub,
                            BinOp::Mul => BigIntBinary::Mul,
                            BinOp::Div => BigIntBinary::Div,
                            BinOp::Rem => BigIntBinary::Rem,
                            BinOp::Exp => BigIntBinary::Exp,
                            BinOp::Shl => BigIntBinary::Shl,
                            BinOp::Sar => BigIntBinary::Sar,
                            BinOp::Shr => BigIntBinary::Shr,
                            BinOp::BitAnd => BigIntBinary::And,
                            BinOp::BitOr => BigIntBinary::Or,
                            _ => BigIntBinary::Xor,
                        };
                        self.bigint_binary(op, &a, &b)?
                    }
                }
            }
        })
    }

    /// `InstanceofOperator(value, target)`.
    fn instance_of(&mut self, value: Value, target: Value) -> JsResult<bool> {
        if target.as_object().is_none() {
            return self.type_error("right side of 'instanceof' is not an object");
        }
        let key = PropertyKey::Symbol(self.symbols.has_instance);
        if let Some(method) = self.get_method(target, key)? {
            let result = self.call(method, target, &[value])?;
            return Ok(self.to_boolean(result));
        }
        if !self.is_callable(target) {
            return self.type_error("right side of 'instanceof' is not callable");
        }
        self.ordinary_has_instance(target, value)
    }

    /// `OrdinaryHasInstance(C, O)` (§7.3.21).
    pub(crate) fn ordinary_has_instance(&mut self, target: Value, value: Value) -> JsResult<bool> {
        if !self.is_callable(target) {
            return Ok(false);
        }
        let target_object = target.as_object().expect("callables are objects");
        let bound = match self.heap.object(target_object).internal() {
            Some(crate::runtime::Internal::Bound { target, .. }) => Some(*target),
            _ => None,
        };
        if let Some(inner) = bound {
            return self.instance_of(value, Value::object(inner));
        }
        let Some(mut object) = value.as_object() else {
            return Ok(false);
        };
        let prototype = self.get(target_object, PropertyKey::String(self.names.prototype))?;
        let Some(prototype) = prototype.as_object() else {
            return self.type_error("function has a non-object prototype");
        };
        while let Some(parent) = self.get_prototype_of(object)? {
            if parent == prototype {
                return Ok(true);
            }
            object = parent;
        }
        Ok(false)
    }
}

/// `Number::exponentiate` (§6.1.6.1.3), where it differs from `powf`.
pub(crate) fn exponentiate(base: f64, exponent: f64) -> f64 {
    if exponent.is_nan() {
        return f64::NAN;
    }
    if base.abs() == 1.0 && exponent.is_infinite() {
        return f64::NAN;
    }
    base.powf(exponent)
}

/// `Number::remainder` (§6.1.6.1.6). Non-negative integers, the common
/// case, take an integer division instead of the much slower `fmod`.
#[inline]
fn remainder(x: f64, y: f64) -> f64 {
    const LIMIT: f64 = 9_007_199_254_740_992.0;
    if x >= 0.0 && y >= 1.0 && x < LIMIT && y < LIMIT {
        let (a, b) = (x as u64, y as u64);
        // Both are integers below 2⁵³, so the conversions are exact; a
        // zero result keeps the dividend's (positive) sign.
        if a as f64 == x && b as f64 == y && !(x == 0.0 && x.is_sign_negative()) {
            return (a % b) as f64;
        }
    }
    x % y
}

/// A comparison of two Numbers.
#[inline(always)]
fn number_compare(op: BinOp, x: f64, y: f64) -> bool {
    match op {
        BinOp::Lt => x < y,
        BinOp::LtEq => x <= y,
        BinOp::Gt => x > y,
        BinOp::GtEq => x >= y,
        BinOp::Eq | BinOp::StrictEq => x == y,
        _ => x != y,
    }
}

/// A binary operator on two Numbers.
#[inline(always)]
fn number_binary(op: BinOp, x: f64, y: f64) -> Value {
    use crate::runtime::{to_int32, to_uint32};
    let shift = || to_uint32(y) & 31;
    match op {
        BinOp::Add => Value::number(x + y),
        BinOp::Sub => Value::number(x - y),
        BinOp::Mul => Value::number(x * y),
        BinOp::Div => Value::number(x / y),
        BinOp::Rem => Value::number(remainder(x, y)),
        BinOp::Exp => Value::number(exponentiate(x, y)),
        BinOp::Shl => Value::number(f64::from(to_int32(x).wrapping_shl(shift()))),
        BinOp::Sar => Value::number(f64::from(to_int32(x) >> shift())),
        BinOp::Shr => Value::number(f64::from(to_uint32(x) >> shift())),
        BinOp::BitAnd => Value::number(f64::from(to_int32(x) & to_int32(y))),
        BinOp::BitOr => Value::number(f64::from(to_int32(x) | to_int32(y))),
        BinOp::BitXor => Value::number(f64::from(to_int32(x) ^ to_int32(y))),
        BinOp::Eq | BinOp::StrictEq => Value::boolean(x == y),
        BinOp::NotEq | BinOp::StrictNotEq => Value::boolean(x != y),
        BinOp::Lt => Value::boolean(x < y),
        BinOp::LtEq => Value::boolean(x <= y),
        BinOp::Gt => Value::boolean(x > y),
        BinOp::GtEq => Value::boolean(x >= y),
        // `in` and `instanceof` need an object on the right; the caller
        // routes them to the slow path, which throws.
        BinOp::In | BinOp::Instanceof => Value::UNDEFINED,
    }
}

/// What one `yield*` call on an async iterator did.
enum AsyncDelegated {
    /// The method was called; its result is to be awaited.
    Called(Value),
    /// There is no `return` method.
    NoReturn,
    /// There is no `throw` method; this is the result of closing the
    /// iterator, to be awaited before the TypeError.
    NoThrow(Value),
}

/// The generator record of `o`, which the caller knows is a generator.
fn generator_mut(agent: &mut Agent, o: ObjectId) -> &mut Generator {
    match agent.heap.object_mut(o).internal_mut() {
        Some(Internal::Generator(g)) => g,
        _ => unreachable!("a generator object"),
    }
}
