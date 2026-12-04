//! The script code cache (PERF-12, `perf.startup`, ADR 0120): compiled
//! classic scripts kept in a heap-independent form, so a later load of the
//! same source in any agent that shares the cache skips parsing and
//! compiling.
//!
//! A [`CodeCache`] is owned by the embedder (one per browsing profile or
//! session) and attached to an agent with a partition key
//! ([`crate::runtime::Agent::set_code_cache`]). An entry is found only by
//! the same partition, the same engine version, the same fast-path setting
//! and the SHA-256 digest of the exact UTF-16 source, so one partition can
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
/// any change to [`Op`] or to what the compiler emits.
pub const ENGINE_CODE_VERSION: u32 = 1;

/// Bounds of a [`CodeCache`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodeCacheLimits {
    /// Entries kept at most.
    pub max_entries: usize,
    /// Bytes of all entries together, as [`ScriptTemplate::bytes`] counts.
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
    digest: [u8; 32],
    fast_paths: bool,
}

#[derive(Debug)]
struct Entry {
    template: Rc<ScriptTemplate>,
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

    /// Bytes held, as [`ScriptTemplate::bytes`] counts.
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
                freed += entry.template.bytes;
            }
            keep
        });
        self.bytes -= freed;
    }

    fn get(&mut self, key: &Key) -> Option<Rc<ScriptTemplate>> {
        self.clock += 1;
        match self.entries.get_mut(key) {
            Some(entry) => {
                entry.last_use = self.clock;
                self.stats.hits += 1;
                Some(Rc::clone(&entry.template))
            }
            None => {
                self.stats.misses += 1;
                None
            }
        }
    }

    fn insert(&mut self, key: Key, template: ScriptTemplate) {
        if template.bytes > self.limits.max_entry_bytes
            || template.bytes > self.limits.max_bytes
            || self.limits.max_entries == 0
        {
            self.stats.rejected += 1;
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.bytes -= old.template.bytes;
        }
        while self.entries.len() >= self.limits.max_entries
            || self.bytes + template.bytes > self.limits.max_bytes
        {
            // Linear in the entry count, which the limits keep small.
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_use)
                .map(|(key, _)| key.clone());
            let Some(oldest) = oldest else { break };
            let entry = self.entries.remove(&oldest).expect("just found");
            self.bytes -= entry.template.bytes;
            self.stats.evictions += 1;
        }
        self.clock += 1;
        self.bytes += template.bytes;
        self.stats.inserts += 1;
        self.entries.insert(
            key,
            Entry {
                template: Rc::new(template),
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
    let mut bytes = Vec::with_capacity(4 + units.len() * 2);
    bytes.extend_from_slice(&ENGINE_CODE_VERSION.to_le_bytes());
    for unit in units {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    Key {
        partition: Rc::clone(partition),
        digest: sha256(&bytes),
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
        cache.get(&key(&self.partition, units, fast_paths))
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
            Some(template) => cache.insert(key(&self.partition, units, fast_paths), template),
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
    };
    heap.alloc_code(code)
}

// ---- SHA-256 (FIPS 180-4) ------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

/// The SHA-256 digest of `data`.
pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut chunks = data.chunks_exact(64);
    for block in chunks.by_ref() {
        compress(&mut h, block);
    }
    let rem = chunks.remainder();
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    let end = if rem.len() < 56 { 64 } else { 128 };
    tail[end - 8..end].copy_from_slice(&bit_len.to_be_bytes());
    compress(&mut h, &tail[..64]);
    if end == 128 {
        compress(&mut h, &tail[64..]);
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn compress(h: &mut [u32; 8], block: &[u8]) {
    let mut w = [0u32; 64];
    for (i, slot) in w.iter_mut().enumerate().take(16) {
        let at = i * 4;
        *slot = u32::from_be_bytes([block[at], block[at + 1], block[at + 2], block[at + 3]]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ (!e & g);
        let t1 = hh
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        hh = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    for (word, add) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
        *word = word.wrapping_add(add);
    }
}

#[cfg(test)]
mod tests {
    use super::sha256;

    fn hex(d: [u8; 32]) -> String {
        d.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sha256_matches_the_fips_examples() {
        assert_eq!(
            hex(sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }
}
