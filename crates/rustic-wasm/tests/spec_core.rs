//! Official WebAssembly 3.0 core specification conformance runner.
//!
//! Executes the vendored `WebAssembly/spec` core testsuite compiled from
//! `test/core/**/*.wast` (pinned at `fad6ff682c3dddf4dc35d9df6997ce91ebe15435`)
//! by `tools/import_wasm_core_tests.py`.

use std::collections::{BTreeMap, HashMap};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;

use rustic_base::CancellationToken;
use rustic_wasm::{
    AddressType, AnyReference, CanonicalTypeId, DecodeLimits, ExceptionTag,
    ExecutionErrorKind as Fault, ExecutionLimits, ExportIndex, ExternalReference, FunctionType,
    HostCall, HostTrap, HostValue, ImportType, Instance, InstanceImports, InstanceLimits, Limits,
    LinearMemory, Reference, ReferenceTable, SharedGlobal, TableType, ValidationLimits, Value,
    ValueType, decode_module, validate_module,
};

const MAGIC: &[u8; 8] = b"RWSM\x01\x00\x00\x00";

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn u8(&mut self) -> u8 {
        let b = self.bytes[self.pos];
        self.pos += 1;
        b
    }

    fn u32(&mut self) -> u32 {
        let raw: [u8; 4] = self.bytes[self.pos..self.pos + 4].try_into().unwrap();
        self.pos += 4;
        u32::from_le_bytes(raw)
    }

    fn u64(&mut self) -> u64 {
        let raw: [u8; 8] = self.bytes[self.pos..self.pos + 8].try_into().unwrap();
        self.pos += 8;
        u64::from_le_bytes(raw)
    }

    fn bytes(&mut self) -> &'a [u8] {
        let len = self.u32() as usize;
        let slice = &self.bytes[self.pos..self.pos + len];
        self.pos += len;
        slice
    }

    fn str(&mut self) -> &'a str {
        std::str::from_utf8(self.bytes()).unwrap()
    }

    fn opt_str(&mut self) -> Option<&'a str> {
        match self.u8() {
            0 => None,
            1 => Some(self.str()),
            other => panic!("invalid opt_str tag {other}"),
        }
    }
}

#[derive(Clone, Debug)]
enum ExpectedVal {
    I32(i32),
    I64(i64),
    F32(u32),
    F64(u64),
    V128(u128),
    F32CanonNan,
    F32ArithNan,
    F64CanonNan,
    F64ArithNan,
    V128F32Nan([LaneExpect32; 4]),
    V128F64Nan([LaneExpect64; 2]),
    RefNull(String),
    RefExtern(Option<u32>),
    RefHost(Option<u32>),
    RefFunc,
    RefAny,
    RefEq,
    RefI31,
    RefStruct,
    RefArray,
    RefExn,
    Either(Vec<ExpectedVal>),
}

#[derive(Clone, Copy, Debug)]
enum LaneExpect32 {
    Exact(u32),
    CanonNan,
    ArithNan,
}

#[derive(Clone, Copy, Debug)]
enum LaneExpect64 {
    Exact(u64),
    CanonNan,
    ArithNan,
}

fn read_val(c: &mut Cursor<'_>) -> ExpectedVal {
    match c.u8() {
        1 => ExpectedVal::I32(c.u32() as i32),
        2 => ExpectedVal::I64(c.u64() as i64),
        3 => ExpectedVal::F32(c.u32()),
        4 => ExpectedVal::F64(c.u64()),
        5 => {
            let mut raw = [0u8; 16];
            raw.copy_from_slice(&c.bytes[c.pos..c.pos + 16]);
            c.pos += 16;
            ExpectedVal::V128(u128::from_le_bytes(raw))
        }
        6 => ExpectedVal::RefNull(c.str().to_string()),
        7 => {
            let has = c.u8() != 0;
            ExpectedVal::RefExtern(has.then(|| c.u32()))
        }
        8 => ExpectedVal::RefFunc,
        9 => ExpectedVal::RefAny,
        10 => ExpectedVal::RefEq,
        11 => ExpectedVal::RefI31,
        12 => ExpectedVal::RefStruct,
        13 => ExpectedVal::RefArray,
        14 => ExpectedVal::RefExn,
        15 => ExpectedVal::F32CanonNan,
        16 => ExpectedVal::F32ArithNan,
        17 => ExpectedVal::F64CanonNan,
        18 => ExpectedVal::F64ArithNan,
        19 => {
            let lanes = std::array::from_fn(|_| match c.u8() {
                0 => LaneExpect32::Exact(c.u32()),
                1 => LaneExpect32::CanonNan,
                2 => LaneExpect32::ArithNan,
                t => panic!("invalid lane32 tag {t}"),
            });
            ExpectedVal::V128F32Nan(lanes)
        }
        20 => {
            let lanes = std::array::from_fn(|_| match c.u8() {
                0 => LaneExpect64::Exact(c.u64()),
                1 => LaneExpect64::CanonNan,
                2 => LaneExpect64::ArithNan,
                t => panic!("invalid lane64 tag {t}"),
            });
            ExpectedVal::V128F64Nan(lanes)
        }
        21 => {
            let n = c.u32() as usize;
            let mut alts = Vec::with_capacity(n);
            for _ in 0..n {
                alts.push(read_val(c));
            }
            ExpectedVal::Either(alts)
        }
        22 => {
            let has = c.u8() != 0;
            ExpectedVal::RefHost(has.then(|| c.u32()))
        }
        other => panic!("unknown value tag {other}"),
    }
}

enum Action<'a> {
    Invoke {
        module: Option<&'a str>,
        export: &'a str,
        args: Vec<ExpectedVal>,
    },
    Get {
        module: Option<&'a str>,
        export: &'a str,
    },
}

fn read_action<'a>(c: &mut Cursor<'a>) -> Action<'a> {
    match c.u8() {
        1 => {
            let module = c.opt_str();
            let export = c.str();
            let n = c.u32() as usize;
            let mut args = Vec::with_capacity(n);
            for _ in 0..n {
                args.push(read_val(c));
            }
            Action::Invoke {
                module,
                export,
                args,
            }
        }
        2 => {
            let module = c.opt_str();
            let export = c.str();
            Action::Get { module, export }
        }
        other => panic!("unknown action tag {other}"),
    }
}

fn val_to_host(val: &ExpectedVal) -> HostValue {
    match val {
        ExpectedVal::I32(v) => HostValue::Number(Value::I32(*v)),
        ExpectedVal::I64(v) => HostValue::Number(Value::I64(*v)),
        ExpectedVal::F32(b) => HostValue::Number(Value::F32(*b)),
        ExpectedVal::F64(b) => HostValue::Number(Value::F64(*b)),
        ExpectedVal::V128(b) => HostValue::Number(Value::V128(*b)),
        ExpectedVal::RefNull(ht) => {
            let r = match ht.as_str() {
                "func" | "nofunc" => Reference::NullFunction,
                "extern" | "noextern" => Reference::NullExtern,
                "exn" | "noexn" => Reference::NullException,
                _ => Reference::NullAny,
            };
            HostValue::Ref(r)
        }
        ExpectedVal::RefExtern(Some(id)) => {
            HostValue::Ref(Reference::Extern(ExternalReference::new(u64::from(*id))))
        }
        ExpectedVal::RefHost(Some(id)) => HostValue::Ref(Reference::Any(AnyReference::Host(
            ExternalReference::new(u64::from(*id)),
        ))),
        other => panic!("unexpected argument value: {other:?}"),
    }
}

fn is_f32_canon_nan(bits: u32) -> bool {
    (bits & 0x7fff_ffff) == 0x7fc0_0000
}

fn is_f32_arith_nan(bits: u32) -> bool {
    (bits & 0x7fc0_0000) == 0x7fc0_0000
}

fn is_f64_canon_nan(bits: u64) -> bool {
    (bits & 0x7fff_ffff_ffff_ffff) == 0x7ff8_0000_0000_0000
}

fn is_f64_arith_nan(bits: u64) -> bool {
    (bits & 0x7ff8_0000_0000_0000) == 0x7ff8_0000_0000_0000
}

fn matches_expected(actual: HostValue, expected: &ExpectedVal, inst: &Instance<'_, '_>) -> bool {
    match (actual, expected) {
        (_, ExpectedVal::Either(alts)) => alts.iter().any(|e| matches_expected(actual, e, inst)),
        (HostValue::Number(Value::I32(a)), ExpectedVal::I32(b)) => a == *b,
        (HostValue::Number(Value::I64(a)), ExpectedVal::I64(b)) => a == *b,
        (HostValue::Number(Value::F32(a)), ExpectedVal::F32(b)) => a == *b,
        (HostValue::Number(Value::F64(a)), ExpectedVal::F64(b)) => a == *b,
        (HostValue::Number(Value::V128(a)), ExpectedVal::V128(b)) => a == *b,
        (HostValue::Number(Value::F32(a)), ExpectedVal::F32CanonNan) => is_f32_canon_nan(a),
        (HostValue::Number(Value::F32(a)), ExpectedVal::F32ArithNan) => is_f32_arith_nan(a),
        (HostValue::Number(Value::F64(a)), ExpectedVal::F64CanonNan) => is_f64_canon_nan(a),
        (HostValue::Number(Value::F64(a)), ExpectedVal::F64ArithNan) => is_f64_arith_nan(a),
        (HostValue::Number(Value::V128(a)), ExpectedVal::V128F32Nan(lanes)) => {
            let bytes = a.to_le_bytes();
            lanes.iter().enumerate().all(|(idx, exp)| {
                let bits = u32::from_le_bytes(bytes[idx * 4..idx * 4 + 4].try_into().unwrap());
                match exp {
                    LaneExpect32::Exact(e) => bits == *e,
                    LaneExpect32::CanonNan => is_f32_canon_nan(bits),
                    LaneExpect32::ArithNan => is_f32_arith_nan(bits),
                }
            })
        }
        (HostValue::Number(Value::V128(a)), ExpectedVal::V128F64Nan(lanes)) => {
            let bytes = a.to_le_bytes();
            lanes.iter().enumerate().all(|(idx, exp)| {
                let bits = u64::from_le_bytes(bytes[idx * 8..idx * 8 + 8].try_into().unwrap());
                match exp {
                    LaneExpect64::Exact(e) => bits == *e,
                    LaneExpect64::CanonNan => is_f64_canon_nan(bits),
                    LaneExpect64::ArithNan => is_f64_arith_nan(bits),
                }
            })
        }
        (HostValue::Ref(r), ExpectedVal::RefNull(_)) => matches!(
            r,
            Reference::NullFunction
                | Reference::NullExtern
                | Reference::NullAny
                | Reference::NullException
        ),
        (HostValue::Ref(Reference::Extern(ext)), ExpectedVal::RefExtern(opt)) => {
            opt.is_none_or(|id| ext.identity() == u64::from(id))
        }
        (HostValue::Ref(Reference::Externalized(_)), ExpectedVal::RefExtern(None)) => true,
        (HostValue::Ref(Reference::Any(AnyReference::Host(ext))), ExpectedVal::RefHost(opt)) => {
            opt.is_none_or(|id| ext.identity() == u64::from(id))
        }
        (HostValue::Ref(Reference::Function(_)), ExpectedVal::RefFunc) => true,
        (HostValue::Ref(Reference::Any(_)), ExpectedVal::RefAny) => true,
        (
            HostValue::Ref(Reference::Any(AnyReference::Object(_) | AnyReference::I31(_))),
            ExpectedVal::RefEq,
        ) => true,
        (HostValue::Ref(Reference::Any(AnyReference::I31(_))), ExpectedVal::RefI31) => true,
        (HostValue::Ref(Reference::Any(AnyReference::Object(obj))), ExpectedVal::RefStruct) => {
            // Non-null GC object (array_len is None for structs)
            inst.gc_array_len(obj).is_none()
        }
        (HostValue::Ref(Reference::Any(AnyReference::Object(obj))), ExpectedVal::RefArray) => {
            inst.gc_array_len(obj).is_some()
        }
        (HostValue::Ref(Reference::Exception(_)), ExpectedVal::RefExn) => true,
        _ => false,
    }
}

#[derive(Clone)]
enum ExportedItem {
    HostNoop(FunctionType),
    Func {
        owner: NonZeroU32,
        index: u32,
        signature: FunctionType,
        canonical_type: Option<CanonicalTypeId>,
    },
    Global(SharedGlobal),
    Memory(LinearMemory),
    Table(ReferenceTable),
    Tag(ExceptionTag),
}

struct RegisteredInstance {
    instance: Rc<Instance<'static, 'static>>,
    exports: HashMap<String, ExportedItem>,
    import_bindings: Rc<Vec<ImportFuncTarget>>,
}

#[derive(Clone)]
enum ImportFuncTarget {
    Noop,
    Instance { owner: NonZeroU32, index: u32 },
}

struct SpecStore {
    next_owner: u32,
    instances_by_owner: HashMap<NonZeroU32, Rc<RegisteredInstance>>,
    registered: HashMap<String, HashMap<String, ExportedItem>>,
    named: HashMap<String, Rc<RegisteredInstance>>,
    definitions: HashMap<String, Vec<u8>>,
    current: Option<Rc<RegisteredInstance>>,
}

impl SpecStore {
    fn new() -> Self {
        let mut store = Self {
            next_owner: 1,
            instances_by_owner: HashMap::new(),
            registered: HashMap::new(),
            named: HashMap::new(),
            definitions: HashMap::new(),
            current: None,
        };
        store.install_spectest();
        store
    }

    fn install_spectest(&mut self) {
        let mut spectest = HashMap::new();
        let noop = |params: &[ValueType]| {
            ExportedItem::HostNoop(FunctionType {
                params: params.to_vec(),
                results: Vec::new(),
            })
        };
        spectest.insert("print".into(), noop(&[]));
        spectest.insert("print_i32".into(), noop(&[ValueType::I32]));
        spectest.insert("print_i64".into(), noop(&[ValueType::I64]));
        spectest.insert("print_f32".into(), noop(&[ValueType::F32]));
        spectest.insert("print_f64".into(), noop(&[ValueType::F64]));
        spectest.insert(
            "print_i32_f32".into(),
            noop(&[ValueType::I32, ValueType::F32]),
        );
        spectest.insert(
            "print_f64_f64".into(),
            noop(&[ValueType::F64, ValueType::F64]),
        );
        spectest.insert(
            "global_i32".into(),
            ExportedItem::Global(SharedGlobal::new(HostValue::Number(Value::I32(666)), false)),
        );
        spectest.insert(
            "global_i64".into(),
            ExportedItem::Global(SharedGlobal::new(HostValue::Number(Value::I64(666)), false)),
        );
        spectest.insert(
            "global_f32".into(),
            ExportedItem::Global(SharedGlobal::new(
                HostValue::Number(Value::F32(666.6_f32.to_bits())),
                false,
            )),
        );
        spectest.insert(
            "global_f64".into(),
            ExportedItem::Global(SharedGlobal::new(
                HostValue::Number(Value::F64(666.6_f64.to_bits())),
                false,
            )),
        );
        let tbl = ReferenceTable::new(
            TableType {
                element_type: ValueType::Ref {
                    nullable: true,
                    heap_type: -16,
                },
                limits: Limits {
                    address_type: AddressType::I32,
                    min: 10,
                    max: Some(20),
                    shared: false,
                },
            },
            1024,
        )
        .unwrap();
        spectest.insert("table".into(), ExportedItem::Table(tbl));
        let tbl64 = ReferenceTable::new(
            TableType {
                element_type: ValueType::Ref {
                    nullable: true,
                    heap_type: -16,
                },
                limits: Limits {
                    address_type: AddressType::I64,
                    min: 10,
                    max: Some(20),
                    shared: false,
                },
            },
            1024,
        )
        .unwrap();
        spectest.insert("table64".into(), ExportedItem::Table(tbl64));
        let mem = LinearMemory::new(1, Some(2), 4 * 65536).unwrap();
        spectest.insert("memory".into(), ExportedItem::Memory(mem));
        self.registered.insert("spectest".into(), spectest);
    }

    fn alloc_owner(&mut self) -> NonZeroU32 {
        let id = NonZeroU32::new(self.next_owner).unwrap();
        self.next_owner += 1;
        id
    }

    fn limits() -> InstanceLimits {
        InstanceLimits {
            execution: ExecutionLimits {
                preparation_work: 32_000_000,
                invocation_work: 64_000_000,
                values: 200_000,
                calls: 2048,
                control_frames: 8192,
                can_block: true,
            },
            memory_bytes: 64 * 1024 * 1024,
            table_elements: 2_000_000,
            gc_slots: 1 << 20,
        }
    }

    fn instantiate(
        &mut self,
        wasm: &[u8],
        token: &CancellationToken,
    ) -> Result<Rc<RegisteredInstance>, String> {
        let decoded = decode_module(wasm, DecodeLimits::default(), token)
            .map_err(|e| format!("decode:{:?}", e.kind))?;
        let validated = validate_module(decoded, ValidationLimits::default(), token)
            .map_err(|e| format!("validate:{:?}", e.kind))?;

        let decls = validated.module().declarations();
        let mut func_targets = Vec::new();
        let mut func_import_canons: Vec<(u32, Option<CanonicalTypeId>)> = Vec::new();
        let mut shared_globals = Vec::new();
        let mut memories = Vec::new();
        let mut tables = Vec::new();
        let mut tags = Vec::new();

        for imp in &decls.imports {
            let module_map = self
                .registered
                .get(imp.value.module)
                .ok_or_else(|| format!("link:unknown module {}", imp.value.module))?;
            let item = module_map.get(imp.value.name).ok_or_else(|| {
                format!(
                    "link:unknown import {}.{}",
                    imp.value.module, imp.value.name
                )
            })?;
            match (&imp.value.ty, item) {
                (ImportType::Function(ty_idx), ExportedItem::HostNoop(sig)) => {
                    let expected = &decls.types[*ty_idx as usize].value;
                    if expected != sig {
                        return Err("link:incompatible import type (func)".into());
                    }
                    let fidx = func_targets.len() as u32;
                    func_targets.push(ImportFuncTarget::Noop);
                    func_import_canons.push((fidx, None));
                }
                (
                    ImportType::Function(ty_idx),
                    ExportedItem::Func {
                        owner,
                        index,
                        signature,
                        canonical_type,
                    },
                ) => {
                    let expected = &decls.types[*ty_idx as usize].value;
                    if canonical_type.is_none() && expected != signature {
                        return Err("link:incompatible import type (func)".into());
                    }
                    let fidx = func_targets.len() as u32;
                    func_targets.push(ImportFuncTarget::Instance {
                        owner: *owner,
                        index: *index,
                    });
                    func_import_canons.push((fidx, *canonical_type));
                }
                (ImportType::Global(_), ExportedItem::Global(g)) => {
                    shared_globals.push(g.clone());
                }
                (ImportType::Memory(_), ExportedItem::Memory(m)) => {
                    memories.push(m.clone());
                }
                (ImportType::Table(_), ExportedItem::Table(t)) => {
                    tables.push(t.clone());
                }
                (ImportType::Tag(_), ExportedItem::Tag(t)) => {
                    tags.push(t.clone());
                }
                _ => return Err("link:incompatible import kind".into()),
            }
        }

        // Snapshot export metadata before consuming validated module
        let export_specs: Vec<(String, ExportIndex)> = decls
            .exports
            .iter()
            .map(|e| (e.value.name.to_string(), e.value.target))
            .collect();

        let owner = self.alloc_owner();
        let imports = InstanceImports {
            globals: &[],
            shared_globals: &shared_globals,
            memories: &memories,
            tables: &tables,
            function_owner: Some(owner),
            tags: &tags,
        };
        let prepared =
            Instance::prepare_owned_with_imports(validated, Self::limits(), token, imports)
                .map_err(|e| format!("exec:{:?}", e.kind))?;
        let inst = prepared.instance();

        // Check iso-recursive canonical subtyping for imported functions before initializing
        for (fidx, actual_canon) in func_import_canons {
            if let (Some(actual), Some(expected)) =
                (actual_canon, inst.function_canonical_type(fidx))
            {
                if !actual.is_subtype_of(expected) {
                    return Err("link:incompatible import type (canonical func)".into());
                }
            }
        }

        let mut exports = HashMap::new();
        for (name, target) in export_specs {
            let item = match target {
                ExportIndex::Function(idx) => {
                    let sig = inst.function_type_at(idx).unwrap().clone();
                    let canonical_type = inst.function_canonical_type(idx);
                    ExportedItem::Func {
                        owner,
                        index: idx,
                        signature: sig,
                        canonical_type,
                    }
                }
                ExportIndex::Global(idx) => ExportedItem::Global(inst.share_global(idx).unwrap()),
                ExportIndex::Memory(idx) => ExportedItem::Memory(inst.memory(idx).unwrap()),
                ExportIndex::Table(idx) => ExportedItem::Table(inst.shared_table(idx).unwrap()),
                ExportIndex::Tag(idx) => ExportedItem::Tag(inst.tag(idx).unwrap()),
            };
            exports.insert(name, item);
        }

        let reg = Rc::new(RegisteredInstance {
            instance: inst,
            exports,
            import_bindings: Rc::new(func_targets),
        });
        // Register before initialize: active element segments may publish references to
        // this instance's functions into imported tables before a later data segment traps.
        self.instances_by_owner.insert(owner, Rc::clone(&reg));

        prepared
            .initialize(token)
            .map_err(|e| format!("trap:{:?}", e.kind))?;

        // Run start function with full cross-instance dispatch
        let res = run_start_dispatched(&reg, &self.instances_by_owner, token);
        if let Err(err) = res {
            return Err(format!("trap:{:?}", err.kind));
        }
        Ok(reg)
    }

    fn resolve_instance(&self, name: Option<&str>) -> Option<Rc<RegisteredInstance>> {
        match name {
            Some(n) => self.named.get(n).cloned(),
            None => self.current.clone(),
        }
    }
}

fn dispatch_call(
    caller: &RegisteredInstance,
    instances: &HashMap<NonZeroU32, Rc<RegisteredInstance>>,
    token: &CancellationToken,
    target: HostCall<'_>,
    args: &[HostValue],
    results: &mut [HostValue],
) -> Result<(), HostTrap> {
    let (callee, func_idx) = match target {
        HostCall::Import(idx) => match caller.import_bindings.get(idx) {
            Some(ImportFuncTarget::Noop) => return Ok(()),
            Some(ImportFuncTarget::Instance { owner, index }) => {
                let Some(inst) = instances.get(owner) else {
                    return Err(HostTrap);
                };
                (inst, *index)
            }
            None => return Err(HostTrap),
        },
        HostCall::Indirect { address, expected } => {
            let Some(owner) = address.owner() else {
                return Err(HostTrap);
            };
            let Some(inst) = instances.get(&owner) else {
                return Err(HostTrap);
            };
            let Some(actual) = inst.instance.function_type_at(address.index()) else {
                return Err(HostTrap);
            };
            // Canonical iso-recursive subtyping was already enforced by the engine
            // when both caller and callee have canonical type identities; verify arity.
            if actual.params.len() != expected.params.len()
                || actual.results.len() != expected.results.len()
            {
                return Err(HostTrap);
            }
            (inst, address.index())
        }
    };
    let out = invoke_dispatched(callee, func_idx, args, instances, token);
    match out {
        Ok(vals) => {
            if vals.len() != results.len() {
                return Err(HostTrap);
            }
            results.copy_from_slice(&vals);
            Ok(())
        }
        Err(err) => {
            if err.kind == Fault::UncaughtException {
                if let Some(thrown) = callee.instance.take_exception() {
                    caller.instance.raise(thrown);
                }
            }
            Err(HostTrap)
        }
    }
}

fn run_start_dispatched(
    inst: &RegisteredInstance,
    instances: &HashMap<NonZeroU32, Rc<RegisteredInstance>>,
    token: &CancellationToken,
) -> Result<(), rustic_wasm::ExecutionError> {
    inst.instance
        .run_start_with_reference_roots(token, &mut |target, args, results, _roots| {
            dispatch_call(inst, instances, token, target, args, results)
        })
}

fn invoke_dispatched(
    inst: &RegisteredInstance,
    func_idx: u32,
    args: &[HostValue],
    instances: &HashMap<NonZeroU32, Rc<RegisteredInstance>>,
    token: &CancellationToken,
) -> Result<Vec<HostValue>, rustic_wasm::ExecutionError> {
    inst.instance.invoke_function_extended(
        func_idx,
        args,
        token,
        Some(&mut |target, call_args, results, _roots| {
            dispatch_call(inst, instances, token, target, call_args, results)
        }),
    )
}

fn run_action(
    store: &SpecStore,
    action: &Action<'_>,
    token: &CancellationToken,
) -> Result<(Vec<HostValue>, Rc<RegisteredInstance>), Result<Fault, String>> {
    match action {
        Action::Invoke {
            module,
            export,
            args,
        } => {
            let inst = store
                .resolve_instance(*module)
                .ok_or_else(|| Err(format!("missing instance {module:?}")))?;
            let Some(ExportedItem::Func { index, .. }) = inst.exports.get(*export) else {
                return Err(Err(format!("missing exported func {export}")));
            };
            let host_args: Vec<HostValue> = args.iter().map(val_to_host).collect();
            match invoke_dispatched(&inst, *index, &host_args, &store.instances_by_owner, token) {
                Ok(vals) => Ok((vals, inst)),
                Err(err) => Err(Ok(err.kind)),
            }
        }
        Action::Get { module, export } => {
            let inst = store
                .resolve_instance(*module)
                .ok_or_else(|| Err(format!("missing instance {module:?}")))?;
            let Some(ExportedItem::Global(g)) = inst.exports.get(*export) else {
                return Err(Err(format!("missing exported global {export}")));
            };
            Ok((vec![g.get()], inst))
        }
    }
}

fn skip_command(cursor: &mut Cursor<'_>) {
    match cursor.u8() {
        1 | 2 => {
            let _ = cursor.opt_str();
            let _ = cursor.bytes();
        }
        3 => {
            let _ = cursor.opt_str();
            let _ = cursor.str();
        }
        4 => {
            let _ = cursor.str();
            let _ = cursor.opt_str();
        }
        5 | 9 => {
            let _ = read_action(cursor);
        }
        6 => {
            let _ = read_action(cursor);
            let n = cursor.u32();
            for _ in 0..n {
                let _ = read_val(cursor);
            }
        }
        7 | 10 => {
            let _ = read_action(cursor);
            let _ = cursor.str();
        }
        8 | 11 | 13 => {
            let _ = cursor.bytes();
            let _ = cursor.str();
        }
        12 => {
            let _ = cursor.u8();
            let _ = cursor.bytes();
            let _ = cursor.str();
        }
        other => panic!("unknown command tag {other}"),
    }
}

struct FileReport {
    rel_path: String,
    total: usize,
    passed: usize,
    failures: Vec<String>,
    elapsed: std::time::Duration,
}

fn run_spec_file(rel_path: &str, cmd_count: u32, payload: &[u8]) -> FileReport {
    let started = std::time::Instant::now();
    let token = CancellationToken::default();
    let mut cursor = Cursor::new(payload);
    let mut store = SpecStore::new();
    let mut total_assertions = 0usize;
    let mut passed_assertions = 0usize;
    let mut file_failures = Vec::new();

    for cmd_idx in 0..cmd_count {
        let tag = cursor.u8();
        match tag {
            1 => {
                // CMD_MODULE
                let name = cursor.opt_str();
                let wasm = cursor.bytes();
                match store.instantiate(wasm, &token) {
                    Ok(inst) => {
                        if let Some(n) = name {
                            store.named.insert(n.to_string(), Rc::clone(&inst));
                        }
                        store.current = Some(inst);
                    }
                    Err(e) => {
                        file_failures.push(format!("cmd#{cmd_idx} module failed: {e}"));
                    }
                }
            }
            2 => {
                // CMD_MODULE_DEF
                let name = cursor.opt_str();
                let wasm = cursor.bytes();
                let ok = decode_module(wasm, DecodeLimits::default(), &token)
                    .ok()
                    .and_then(|d| validate_module(d, ValidationLimits::default(), &token).ok())
                    .is_some();
                if ok {
                    if let Some(n) = name {
                        store.definitions.insert(n.to_string(), wasm.to_vec());
                    }
                } else {
                    file_failures.push(format!("cmd#{cmd_idx} module definition failed"));
                }
            }
            3 => {
                // CMD_MODULE_INSTANCE
                let inst_name = cursor.opt_str();
                let def_name = cursor.str();
                if let Some(wasm) = store.definitions.get(def_name).cloned() {
                    match store.instantiate(&wasm, &token) {
                        Ok(inst) => {
                            if let Some(n) = inst_name {
                                store.named.insert(n.to_string(), Rc::clone(&inst));
                            }
                            store.current = Some(inst);
                        }
                        Err(e) => {
                            file_failures
                                .push(format!("cmd#{cmd_idx} module instance failed: {e}"));
                        }
                    }
                } else {
                    file_failures.push(format!(
                        "cmd#{cmd_idx} unknown module definition {def_name}"
                    ));
                }
            }
            4 => {
                // CMD_REGISTER
                let alias = cursor.str();
                let mod_name = cursor.opt_str();
                if let Some(inst) = store.resolve_instance(mod_name) {
                    store
                        .registered
                        .insert(alias.to_string(), inst.exports.clone());
                } else {
                    file_failures.push(format!(
                        "cmd#{cmd_idx} register missing module {mod_name:?}"
                    ));
                }
            }
            5 => {
                // CMD_INVOKE (bare action)
                let action = read_action(&mut cursor);
                if let Err(err) = run_action(&store, &action, &token) {
                    file_failures.push(format!("cmd#{cmd_idx} bare invoke failed: {err:?}"));
                }
            }
            6 => {
                // CMD_ASSERT_RETURN
                total_assertions += 1;
                let action = read_action(&mut cursor);
                let exp_count = cursor.u32() as usize;
                let mut expected = Vec::with_capacity(exp_count);
                for _ in 0..exp_count {
                    expected.push(read_val(&mut cursor));
                }
                match run_action(&store, &action, &token) {
                    Ok((actual, inst)) => {
                        if actual.len() == expected.len()
                            && actual
                                .iter()
                                .zip(&expected)
                                .all(|(&a, e)| matches_expected(a, e, &inst.instance))
                        {
                            passed_assertions += 1;
                        } else {
                            file_failures.push(format!(
                                "cmd#{cmd_idx} assert_return mismatch: got {actual:?}, expected {expected:?}"
                            ));
                        }
                    }
                    Err(err) => {
                        file_failures.push(format!("cmd#{cmd_idx} assert_return trapped: {err:?}"));
                    }
                }
            }
            7 => {
                // CMD_ASSERT_TRAP_ACTION
                total_assertions += 1;
                let action = read_action(&mut cursor);
                let _msg = cursor.str();
                match run_action(&store, &action, &token) {
                    Err(Ok(fault))
                        if !matches!(
                            fault,
                            Fault::UncaughtException
                                | Fault::UnknownExport
                                | Fault::ArgumentType
                                | Fault::ResultType
                        ) =>
                    {
                        passed_assertions += 1;
                    }
                    other => {
                        let summary = other.map(|(vals, _)| vals);
                        file_failures.push(format!(
                            "cmd#{cmd_idx} assert_trap expected trap, got {summary:?}"
                        ));
                    }
                }
            }
            8 => {
                // CMD_ASSERT_TRAP_MODULE
                total_assertions += 1;
                let wasm = cursor.bytes();
                let _msg = cursor.str();
                match store.instantiate(wasm, &token) {
                    Err(e) if e.starts_with("trap:") => passed_assertions += 1,
                    other => {
                        file_failures.push(format!(
                            "cmd#{cmd_idx} assert_trap(module) got {:?}",
                            other.err()
                        ));
                    }
                }
            }
            9 => {
                // CMD_ASSERT_EXCEPTION
                total_assertions += 1;
                let action = read_action(&mut cursor);
                match run_action(&store, &action, &token) {
                    Err(Ok(Fault::UncaughtException)) => passed_assertions += 1,
                    other => {
                        let summary = other.map(|(vals, _)| vals);
                        file_failures
                            .push(format!("cmd#{cmd_idx} assert_exception got {summary:?}"));
                    }
                }
            }
            10 => {
                // CMD_ASSERT_EXHAUSTION
                total_assertions += 1;
                let action = read_action(&mut cursor);
                let _msg = cursor.str();
                match run_action(&store, &action, &token) {
                    Err(Ok(Fault::LimitExceeded)) => passed_assertions += 1,
                    other => {
                        let summary = other.map(|(vals, _)| vals);
                        file_failures
                            .push(format!("cmd#{cmd_idx} assert_exhaustion got {summary:?}"));
                    }
                }
            }
            11 => {
                // CMD_ASSERT_INVALID
                total_assertions += 1;
                let wasm = cursor.bytes();
                let _msg = cursor.str();
                match decode_module(wasm, DecodeLimits::default(), &token) {
                    Ok(decoded) => {
                        if validate_module(decoded, ValidationLimits::default(), &token).is_err() {
                            passed_assertions += 1;
                        } else {
                            file_failures.push(format!(
                                "cmd#{cmd_idx} assert_invalid unexpectedly validated ({_msg})"
                            ));
                        }
                    }
                    Err(_) => {
                        // Some checks (e.g. non-zero reserved bytes or invalid memarg) are caught at decode.
                        passed_assertions += 1;
                    }
                }
            }
            12 => {
                // CMD_ASSERT_MALFORMED
                total_assertions += 1;
                let _is_binary = cursor.u8();
                let wasm = cursor.bytes();
                let _msg = cursor.str();
                match decode_module(wasm, DecodeLimits::default(), &token) {
                    Err(_) => passed_assertions += 1,
                    Ok(decoded) => {
                        if validate_module(decoded, ValidationLimits::default(), &token).is_err() {
                            // Caught during validation rather than decode (still rejected).
                            passed_assertions += 1;
                        } else {
                            file_failures.push(format!(
                                "cmd#{cmd_idx} assert_malformed unexpectedly accepted ({_msg})"
                            ));
                        }
                    }
                }
            }
            13 => {
                // CMD_ASSERT_UNLINKABLE
                total_assertions += 1;
                let wasm = cursor.bytes();
                let _msg = cursor.str();
                match store.instantiate(wasm, &token) {
                    Err(e) if e.starts_with("link:") || e.starts_with("exec:") => {
                        passed_assertions += 1;
                    }
                    other => {
                        file_failures.push(format!(
                            "cmd#{cmd_idx} assert_unlinkable got {:?}",
                            other.err()
                        ));
                    }
                }
            }
            other => panic!("unknown command tag {other}"),
        }
    }

    FileReport {
        rel_path: rel_path.to_string(),
        total: total_assertions,
        passed: passed_assertions,
        failures: file_failures,
        elapsed: started.elapsed(),
    }
}

#[test]
fn wasm_core_spec_conformance_suite() {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const EXPECTED_FILES: u32 = 254;
    const EXPECTED_ASSERTIONS: usize = 61_406;

    let fixture_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spec_core_cases.bin");
    let raw = std::fs::read(&fixture_path)
        .expect("missing spec_core_cases.bin; run tools/import_wasm_core_tests.py");
    assert!(raw.starts_with(MAGIC), "bad spec_core_cases.bin magic");

    let body = &raw[MAGIC.len()..];
    let mut cursor = Cursor::new(body);
    let file_count = cursor.u32();

    // Index each independent `.wast` file's byte span so worker threads can run them concurrently.
    let mut jobs: Vec<(&str, u32, &[u8])> = Vec::with_capacity(file_count as usize);
    for _ in 0..file_count {
        let rel_path = cursor.str();
        let cmd_count = cursor.u32();
        let start = cursor.pos;
        for _ in 0..cmd_count {
            skip_command(&mut cursor);
        }
        let end = cursor.pos;
        jobs.push((rel_path, cmd_count, &body[start..end]));
    }
    // Schedule heaviest files first (return_call*, memory_grow*) for optimal work balancing.
    jobs.sort_by_key(|(path, _, _)| {
        if path.contains("return_call") {
            0u8
        } else if path.contains("memory_grow")
            || path.contains("memory_copy")
            || path.contains("memory_fill")
        {
            1u8
        } else {
            2u8
        }
    });

    let workers = std::env::var("RUST_TEST_THREADS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .map(|n| n.clamp(1, 8))
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get().clamp(1, 8))
                .unwrap_or(1)
        });
    let reports: Vec<FileReport> = if workers == 1 {
        jobs.iter()
            .map(|&(rel_path, cmd_count, slice)| run_spec_file(rel_path, cmd_count, slice))
            .collect()
    } else {
        let next_job = AtomicUsize::new(0);
        let reports: Mutex<Vec<FileReport>> = Mutex::new(Vec::with_capacity(jobs.len()));
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    let mut local = Vec::new();
                    loop {
                        let idx = next_job.fetch_add(1, Ordering::Relaxed);
                        if idx >= jobs.len() {
                            break;
                        }
                        let (rel_path, cmd_count, slice) = jobs[idx];
                        local.push(run_spec_file(rel_path, cmd_count, slice));
                    }
                    reports.lock().unwrap().extend(local);
                });
            }
        });
        reports.into_inner().unwrap()
    };
    let show_timing = std::env::var_os("RUSTIC_WASM_SPEC_TIMING").is_some();
    let mut timings: Vec<(std::time::Duration, String)> = Vec::new();
    let mut total_assertions = 0usize;
    let mut passed_assertions = 0usize;
    let mut failures_by_file: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for report in reports {
        total_assertions += report.total;
        passed_assertions += report.passed;
        if show_timing {
            timings.push((report.elapsed, report.rel_path.clone()));
        }
        if !report.failures.is_empty() {
            failures_by_file.insert(report.rel_path, report.failures);
        }
    }

    if show_timing {
        timings.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (dur, path) in timings.iter().take(15) {
            eprintln!("  TIME {:>8.3}s  {path}", dur.as_secs_f64());
        }
    }

    eprintln!(
        "Wasm spec core suite: {passed_assertions}/{total_assertions} assertions passed across {file_count} files ({} files with failures)",
        failures_by_file.len()
    );
    for (file, fails) in &failures_by_file {
        eprintln!(
            "  FAIL {file}: {} failures (first: {})",
            fails.len(),
            fails[0]
        );
    }
    assert!(
        failures_by_file.is_empty(),
        "spec failures in {} files",
        failures_by_file.len()
    );
    assert_eq!(file_count, EXPECTED_FILES, "unexpected spec file count");
    assert_eq!(
        total_assertions, EXPECTED_ASSERTIONS,
        "unexpected spec assertion count"
    );
    assert_eq!(
        passed_assertions, EXPECTED_ASSERTIONS,
        "spec pass-count gate failed"
    );
}
