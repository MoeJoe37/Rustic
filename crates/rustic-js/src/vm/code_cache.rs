//! The script code cache (PERF-12, `perf.startup`, ADR 0120): compiled
//! classic scripts kept in a heap-independent form, so a later load of the
//! same source in any agent that shares the cache skips parsing and
//! compiling.
//!
//! A [`CodeCache`] is owned by the embedder (one per browsing profile or
//! session) and attached to an agent with a partition key
//! ([`crate::runtime::Agent::set_code_cache`]). An entry is found only by
//! the same partition, the same engine version, the same fast-path setting
//! and the exact UTF-16 source (a hash picks the bucket; the entry keeps
//! the source and a hit compares it unit for unit), so one partition can
//! neither read nor time another's entries. The cache is bounded by entry
//! count and bytes and evicts the least recently used entry first; it is
//! never written to disk.
//!
//! A cached script is a [`ScriptTemplate`]: each function's ops in their
//! generic form (quickened forms are per agent), its constants as code
//! units, numbers and BigInt digits instead of heap handles, and the
//! templates of nested functions. Instantiating it allocates fresh code,
//! strings and caches in the agent's heap, exactly what compiling would
//! have made: inline caches, template objects and quickened ops start
//! empty.

use std::cell::Cell;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

use super::bytecode::{CodeId, FunctionCode, FunctionKind, Handler, NamedSite, Op, TemplateSite};
use super::fast_path;
use crate::runtime::{BigInt, Heap, JsStr, Kind, OutOfMemory, StringId, Value};

/// Part of every cache key: entries made by another build of the engine,
/// whose bytecode may mean something else, are never found. Bump it with
/// any change to the bytecode (`Op`) or to what the compiler emits.
pub const ENGINE_CODE_VERSION: u32 = 1;

/// Bounds of a [`CodeCache`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodeCacheLimits {
    /// Entries kept at most.
    pub max_entries: usize,
    /// Bytes of all entries together: [`ScriptTemplate::bytes`] plus two
    /// per source code unit.
    pub max_bytes: usize,
    /// Larger entries are not kept.
    pub max_entry_bytes: usize,
    /// Shorter sources (in UTF-16 code units) are compiled every time:
    /// hashing and instantiating would cost about as much as compiling.
    pub min_source_units: usize,
}

impl Default for CodeCacheLimits {
    fn default() -> Self {
        Self {
            max_entries: 256,
            max_bytes: 32 << 20,
            max_entry_bytes: 4 << 20,
            min_source_units: 64,
        }
    }
}

/// Counts of what a [`CodeCache`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodeCacheStats {
    /// Loads that found an entry.
    pub hits: u64,
    /// Loads that compiled.
    pub misses: u64,
    /// Entries stored.
    pub inserts: u64,
    /// Entries dropped to stay within the limits.
    pub evictions: u64,
    /// Compiled scripts not stored: too large, or holding something the
    /// template cannot describe.
    pub rejected: u64,
}

/// What finds an entry.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    partition: Rc<str>,
    /// A hash of the engine version and the source; the entry's own
    /// `source` decides a hit.
    digest: u64,
    fast_paths: bool,
}

#[derive(Debug)]
struct Entry {
    /// The exact source the template was compiled from.
    source: Box<[u16]>,
    template: Rc<ScriptTemplate>,
    /// Bytes charged: the template and the source.
    bytes: usize,
    last_use: u64,
}

/// A bounded, partitioned, in-memory cache of compiled classic scripts.
pub struct CodeCache {
    limits: CodeCacheLimits,
    entries: HashMap<Key, Entry>,
    bytes: usize,
    clock: u64,
    stats: CodeCacheStats,
}

impl fmt::Debug for CodeCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodeCache")
            .field("limits", &self.limits)
            .field("entries", &self.entries.len())
            .field("bytes", &self.bytes)
            .field("stats", &self.stats)
            .finish()
    }
}

impl Default for CodeCache {
    fn default() -> Self {
        Self::new(CodeCacheLimits::default())
    }
}

impl CodeCache {
    /// An empty cache with these bounds.
    pub fn new(limits: CodeCacheLimits) -> Self {
        Self {
            limits,
            entries: HashMap::new(),
            bytes: 0,
            clock: 0,
            stats: CodeCacheStats::default(),
        }
    }

    /// The cache's bounds.
    pub fn limits(&self) -> CodeCacheLimits {
        self.limits
    }

    /// Entries held.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no entry is held.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Bytes held: templates and their sources.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Counts of hits, misses, inserts, evictions and rejections.
    pub fn stats(&self) -> CodeCacheStats {
        self.stats
    }

    /// Drop every entry (a profile's "clear browsing data").
    pub fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    /// Drop the entries of one partition.
    pub fn clear_partition(&mut self, partition: &str) {
        let mut freed = 0;
        self.entries.retain(|key, entry| {
            let keep = &*key.partition != partition;
            if !keep {
                freed += entry.bytes;
            }
            keep
        });
        self.bytes -= freed;
    }

    fn get(&mut self, key: &Key, units: &[u16]) -> Option<Rc<ScriptTemplate>> {
        self.clock += 1;
        match self.entries.get_mut(key) {
            Some(entry) if *entry.source == *units => {
                entry.last_use = self.clock;
                self.stats.hits += 1;
                Some(Rc::clone(&entry.template))
            }
            _ => {
                self.stats.misses += 1;
                None
            }
        }
    }

    fn insert(&mut self, key: Key, units: &[u16], template: ScriptTemplate) {
        let bytes = template.bytes + units.len() * 2;
        if bytes > self.limits.max_entry_bytes
            || bytes > self.limits.max_bytes
            || self.limits.max_entries == 0
        {
            self.stats.rejected += 1;
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.bytes -= old.bytes;
        }
        while self.entries.len() >= self.limits.max_entries
            || self.bytes + bytes > self.limits.max_bytes
        {
            // Linear in the entry count, which the limits keep small.
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_use)
                .map(|(key, _)| key.clone());
            let Some(oldest) = oldest else { break };
            let entry = self.entries.remove(&oldest).expect("just found");
            self.bytes -= entry.bytes;
            self.stats.evictions += 1;
        }
        self.clock += 1;
        self.bytes += bytes;
        self.stats.inserts += 1;
        self.entries.insert(
            key,
            Entry {
                source: units.into(),
                template: Rc::new(template),
                bytes,
                last_use: self.clock,
            },
        );
    }
}

/// A cache shared by the agents of one profile, and the partition one
/// agent's scripts are kept under.
#[derive(Clone, Debug)]
pub(crate) struct CodeCacheHandle {
    pub(crate) cache: Rc<std::cell::RefCell<CodeCache>>,
    pub(crate) partition: Rc<str>,
}

/// The key of `units` in `partition`.
fn key(partition: &Rc<str>, units: &[u16], fast_paths: bool) -> Key {
    use std::hash::{Hash, Hasher};
    // A fixed-key SipHash: it only picks the bucket, so it needs no
    // secret; the comparison with the stored source decides a hit.
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    ENGINE_CODE_VERSION.hash(&mut hasher);
    units.hash(&mut hasher);
    Key {
        partition: Rc::clone(partition),
        digest: hasher.finish(),
        fast_paths,
    }
}

impl CodeCacheHandle {
    /// The cached script for `units`, if any.
    pub(crate) fn lookup(&self, units: &[u16], fast_paths: bool) -> Option<Rc<ScriptTemplate>> {
        let mut cache = self.cache.borrow_mut();
        if units.len() < cache.limits.min_source_units {
            return None;
        }
        cache.get(&key(&self.partition, units, fast_paths), units)
    }

    /// Keep the script compiled from `units` as `code`, if the template
    /// can describe it.
    pub(crate) fn store(&self, heap: &Heap, units: &[u16], fast_paths: bool, code: CodeId) {
        let mut cache = self.cache.borrow_mut();
        if units.len() < cache.limits.min_source_units {
            return;
        }
        let limit = cache.limits.max_entry_bytes;
        match ScriptTemplate::capture(heap, code, limit) {
            Some(template) => {
                cache.insert(key(&self.partition, units, fast_paths), units, template)
            }
            None => cache.stats.rejected += 1,
        }
    }
}

/// A constant of a [`FunctionTemplate`].
#[derive(Debug)]
enum Constant {
    /// A value with no heap part: a Number, a Boolean, null, undefined.
    Plain(Value),
    /// A string; `atom` when the compiler interned it.
    String { units: Box<[u16]>, atom: bool },
    /// A BigInt literal.
    BigInt(BigInt),
}

/// A block scope of a [`FunctionTemplate`]: its binding names, as code
/// units, and their flags.
type ScopeTemplate = Box<[(Box<[u16]>, u8)]>;

/// One function of a [`ScriptTemplate`]: a [`FunctionCode`] without heap
/// handles.
#[derive(Debug)]
struct FunctionTemplate {
    ops: Box<[Op]>,
    constants: Box<[Constant]>,
    functions: Box<[FunctionTemplate]>,
    scopes: Box<[ScopeTemplate]>,
    handlers: Box<[Handler]>,
    registers: u16,
    params: u16,
    length: u16,
    name: Box<[u16]>,
    strict: bool,
    kind: FunctionKind,
    generator: bool,
    is_async: bool,
    sites: Box<[Box<[u16]>]>,
    call_sites: u16,
    templates: Box<[(u32, u32)]>,
    arguments_map: Option<Box<[u16]>>,
}

/// A compiled classic script in a form any agent can instantiate.
#[derive(Debug)]
pub struct ScriptTemplate {
    root: FunctionTemplate,
    /// What the template is charged as in a [`CodeCache`].
    bytes: usize,
}

impl ScriptTemplate {
    /// Bytes this template is counted as.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Describe the script compiled as `code`, or `None` if it holds
    /// something a template cannot describe (debugger tables, an object
    /// constant) or is larger than `limit` bytes.
    fn capture(heap: &Heap, code: CodeId, limit: usize) -> Option<Self> {
        let mut bytes = 0;
        let root = capture_function(heap, code, &mut bytes, limit, 0)?;
        Some(Self { root, bytes })
    }

    /// Allocate the script's code in `heap`; the result is a script's
    /// code, ready for [`crate::runtime::Agent::run_script`].
    pub(crate) fn instantiate(&self, heap: &mut Heap) -> Result<CodeId, OutOfMemory> {
        instantiate_function(heap, &self.root)
    }
}

/// Nested functions deeper than this make a script uncacheable; the
/// compiler bounds nesting far below it, so this only keeps the recursion
/// below honest.
const MAX_TEMPLATE_DEPTH: usize = 1024;

fn units_of(heap: &Heap, id: StringId) -> Box<[u16]> {
    heap.string(id).units().collect()
}

fn capture_function(
    heap: &Heap,
    id: CodeId,
    bytes: &mut usize,
    limit: usize,
    depth: usize,
) -> Option<FunctionTemplate> {
    if depth > MAX_TEMPLATE_DEPTH {
        return None;
    }
    let code: &FunctionCode = heap.code(id);
    if code.debug.is_some() {
        return None;
    }
    let mut constants = Vec::with_capacity(code.constants.len());
    for &value in &code.constants {
        constants.push(match value.kind() {
            Kind::Undefined | Kind::Null | Kind::Boolean(_) | Kind::Number(_) => {
                *bytes += 16;
                Constant::Plain(value)
            }
            Kind::String(s) => {
                let units = units_of(heap, s);
                *bytes += 24 + units.len() * 2;
                Constant::String {
                    units,
                    atom: heap.interned.get(s.0),
                }
            }
            Kind::BigInt(b) => {
                *bytes += 64;
                Constant::BigInt(heap.bigint(b).clone())
            }
            Kind::Symbol(_) | Kind::Object(_) | Kind::Uninitialized => return None,
        });
    }
    let ops: Box<[Op]> = code
        .ops
        .iter()
        .map(|op| fast_path::generic(op.get()))
        .collect();
    *bytes += ops.len() * std::mem::size_of::<Op>()
        + code.handlers.len() * std::mem::size_of::<Handler>()
        + std::mem::size_of::<FunctionTemplate>();
    let scopes: Box<[_]> = code
        .scopes
        .iter()
        .map(|scope| {
            scope
                .iter()
                .map(|&(name, flags)| {
                    let units = units_of(heap, name);
                    *bytes += 24 + units.len() * 2;
                    (units, flags)
                })
                .collect()
        })
        .collect();
    let sites: Box<[_]> = code
        .sites
        .iter()
        .map(|site| {
            let units = units_of(heap, site.name);
            *bytes += 16 + units.len() * 2;
            units
        })
        .collect();
    if *bytes > limit {
        return None;
    }
    let mut functions = Vec::with_capacity(code.functions.len());
    for &f in &code.functions {
        functions.push(capture_function(heap, f, bytes, limit, depth + 1)?);
    }
    Some(FunctionTemplate {
        ops,
        constants: constants.into_boxed_slice(),
        functions: functions.into_boxed_slice(),
        scopes,
        handlers: code.handlers.clone().into_boxed_slice(),
        registers: code.registers,
        params: code.params,
        length: code.length,
        name: units_of(heap, code.name),
        strict: code.strict,
        kind: code.kind,
        generator: code.generator,
        is_async: code.is_async,
        sites,
        call_sites: u16::try_from(code.call_sites.len()).ok()?,
        templates: code.templates.iter().map(|t| (t.first, t.count)).collect(),
        arguments_map: code.arguments_map.clone(),
    })
}

fn instantiate_function(heap: &mut Heap, t: &FunctionTemplate) -> Result<CodeId, OutOfMemory> {
    let mut functions = Vec::with_capacity(t.functions.len());
    for f in t.functions.iter() {
        functions.push(instantiate_function(heap, f)?);
    }
    let mut constants = Vec::with_capacity(t.constants.len());
    for constant in t.constants.iter() {
        constants.push(match constant {
            Constant::Plain(value) => *value,
            Constant::String { units, atom: true } => {
                Value::string(heap.intern(&JsStr::from_units(units))?)
            }
            Constant::String { units, atom: false } => {
                Value::string(heap.alloc_string(JsStr::from_units(units))?)
            }
            Constant::BigInt(b) => Value::bigint(heap.alloc_bigint(b.clone())?),
        });
    }
    let mut scopes = Vec::with_capacity(t.scopes.len());
    for scope in t.scopes.iter() {
        let mut names = Vec::with_capacity(scope.len());
        for (units, flags) in scope.iter() {
            names.push((heap.intern(&JsStr::from_units(units))?, *flags));
        }
        scopes.push(Rc::new(names));
    }
    let mut sites = Vec::with_capacity(t.sites.len());
    for units in t.sites.iter() {
        sites.push(NamedSite::new(heap.intern(&JsStr::from_units(units))?));
    }
    let code = FunctionCode {
        ops: t.ops.iter().map(|&op| Cell::new(op)).collect(),
        constants,
        functions,
        scopes,
        handlers: t.handlers.to_vec(),
        registers: t.registers,
        params: t.params,
        length: t.length,
        name: heap.intern(&JsStr::from_units(&t.name))?,
        strict: t.strict,
        kind: t.kind,
        generator: t.generator,
        is_async: t.is_async,
        sites: sites.into_boxed_slice(),
        call_sites: (0..t.call_sites).map(|_| Cell::default()).collect(),
        deopts: Cell::new(0),
        templates: t
            .templates
            .iter()
            .map(|&(first, count)| TemplateSite {
                first,
                count,
                object: Cell::new(Value::UNDEFINED),
            })
            .collect(),
        arguments_map: t.arguments_map.clone(),
        debug: None,
        jit: Default::default(),
    };
    heap.alloc_code(code)
}
