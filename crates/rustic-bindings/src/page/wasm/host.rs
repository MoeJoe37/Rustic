use rustic_wasm::{
    AnyReference, ExceptionTag, ExecutionError, ExecutionErrorKind, ExternalReference,
    FunctionAddress, GcObject, HostCall, HostTrap, HostValue, LinearMemory, Reference,
    ReferenceRoot, ReferenceTable, SharedGlobal, TableEntry, TracingHostDispatch,
};

use super::super::events::PrivateArray;
use super::instance::{
    LINK_ERROR, RUNTIME_ERROR, Runtime, execution_error, find, owner_value, root_value,
};
use super::*;

// Direct numeric calls can cross instance boundaries without calling the
// JS VM. Bound those frames as well as callback-driven reentry.
const MAX_HOST_DEPTH: u8 = 32;
const MAX_RESULT_ITERATIONS: usize = 1_000_000;

#[derive(Clone, Copy)]
pub(super) struct Bindings {
    pub functions: PrivateArray,
    pub globals: PrivateArray,
    pub memories: PrivateArray,
    pub tables: PrivateArray,
    pub tags: PrivateArray,
}

#[derive(Default)]
pub(super) struct LinkedState {
    pub globals: Vec<SharedGlobal>,
    pub memories: Vec<LinearMemory>,
    pub tables: Vec<ReferenceTable>,
    pub tags: Vec<ExceptionTag>,
}

pub(super) fn read_imports(
    agent: &mut Agent,
    module: &Module,
    imports: Value,
) -> JsResult<PrivateArray> {
    if !module.imports.is_empty() && imports == Value::UNDEFINED {
        return agent.type_error("the WebAssembly module requires imports");
    }
    let resolved = PrivateArray::new(agent, &[])?;
    with_root(agent, resolved.value(), |agent| {
        for (index, import) in module.imports.iter().enumerate() {
            let name_bytes = (import.module.len() + import.name.len()) as u64;
            agent.spend_native_work(name_bytes.div_ceil(64).max(1))?;
            let key = agent.heap.key(module.text(&import.module))?;
            let namespace = agent.get_v(imports, key)?;
            let Some(namespace) = namespace.as_object() else {
                return agent.type_error("WebAssembly import namespace must be an object");
            };
            let key = agent.heap.key(module.text(&import.name))?;
            let value = agent.get(namespace, key)?;
            let accepted = match import.ty {
                ImportType::Function(_) => agent.is_callable(value),
                ImportType::Global(ty) => global::accepts_import(agent, value, ty)?,
                ImportType::Memory(_) => memory::find(agent, value).is_some(),
                ImportType::Table(ty) => table::accepts_import(agent, value, ty),
                ImportType::Tag(_) => exception::find(agent, value).is_some(),
            };
            if !accepted {
                return Err(wasm_error(agent, LINK_ERROR, "invalid WebAssembly import"));
            }
            resolved.set(agent, u32::try_from(index).map_err(|_| OutOfMemory)?, value)?;
        }
        Ok(resolved)
    })
}

pub(super) fn link(
    agent: &mut Agent,
    validated: &ValidatedModule<'_>,
    resolved: PrivateArray,
    bindings: Bindings,
) -> JsResult<LinkedState> {
    let declarations = validated.module().declarations();
    let mut linked = LinkedState::default();
    let globals = &mut linked.globals;
    let mut functions = 0u32;
    for (index, entry) in declarations.imports.iter().enumerate() {
        agent.check_native_work()?;
        let value = resolved.get(agent, u32::try_from(index).map_err(|_| OutOfMemory)?)?;
        match entry.value.ty {
            ImportType::Function(ty) => {
                let expected = &declarations.types[ty as usize].value;
                let size = expected.params.len() + expected.results.len();
                agent.spend_native_work(size as u64)?;
                if !expected
                    .params
                    .iter()
                    .chain(&expected.results)
                    .copied()
                    .all(HostValue::supports_extended)
                {
                    return Err(wasm_error(
                        agent,
                        LINK_ERROR,
                        "unsupported WebAssembly function import signature",
                    ));
                }
                if let Some(record) = function_record(agent, value)? {
                    let (owner, function) = function_parts(agent, record)?;
                    let runtime = find(agent, owner).expect("export owner");
                    let actual = runtime
                        .function_type_at(function)
                        .expect("export signature");
                    if actual != expected {
                        return Err(wasm_error(
                            agent,
                            LINK_ERROR,
                            "WebAssembly function signature mismatch",
                        ));
                    }
                }
                bindings.functions.set(agent, functions, value)?;
                functions = functions.checked_add(1).ok_or(OutOfMemory)?;
            }
            ImportType::Global(ty) => {
                globals.try_reserve(1).map_err(|_| OutOfMemory)?;
                if let Some(global) = global::find(agent, value) {
                    let index = u32::try_from(globals.len()).map_err(|_| OutOfMemory)?;
                    bindings.globals.set(agent, index, value)?;
                    globals.push(global.state.clone());
                } else {
                    // A primitive import is an independent immutable cell. The
                    // interpreter checks the declared mutability before start.
                    globals.push(SharedGlobal::new(
                        to_host_value(agent, value, ty.value_type)?,
                        false,
                    ));
                }
            }
            ImportType::Memory(_) => {
                let memory = memory::find(agent, value).expect("resolved Memory");
                let memories = &mut linked.memories;
                memories.try_reserve(1).map_err(|_| OutOfMemory)?;
                let index = u32::try_from(memories.len()).map_err(|_| OutOfMemory)?;
                bindings.memories.set(agent, index, value)?;
                memories.push((*memory).clone());
            }
            ImportType::Table(ty) => {
                let tables = &mut linked.tables;
                tables.try_reserve(1).map_err(|_| OutOfMemory)?;
                let index = u32::try_from(tables.len()).map_err(|_| OutOfMemory)?;
                bindings.tables.set(agent, index, value)?;
                tables.push(table::link(agent, value, ty)?);
            }
            ImportType::Tag(_) => {
                let tag = exception::find(agent, value).expect("resolved Tag");
                let tags = &mut linked.tags;
                tags.try_reserve(1).map_err(|_| OutOfMemory)?;
                let index = u32::try_from(tags.len()).map_err(|_| OutOfMemory)?;
                bindings.tags.set(agent, index, value)?;
                tags.push((*tag).clone());
            }
        }
    }
    Ok(linked)
}

pub(super) fn function_record(
    agent: &mut Agent,
    function: Value,
) -> JsResult<Option<PrivateArray>> {
    if !agent.is_callable(function) {
        return Ok(None);
    }
    with_page(agent, |agent, page| {
        Ok(PrivateArray::from_value(
            agent.weak_map_get(page.wasm_calls, function),
        ))
    })
}

pub(super) fn function_parts(agent: &mut Agent, record: PrivateArray) -> JsResult<(Value, u32)> {
    let instance = record.get(agent, 0)?;
    // Private records store the original u32 index, exactly represented.
    let function = record.get(agent, 1)?.as_number().expect("export index");
    Ok((instance, function as u32))
}

pub(super) fn instance_record(agent: &mut Agent, instance: Value) -> JsResult<PrivateArray> {
    with_page(agent, |agent, page| {
        Ok(
            PrivateArray::from_value(agent.weak_map_get(page.wasm_calls, instance))
                .expect("instance bindings"),
        )
    })
}

/// Run Wasm with host dispatch. A JavaScript throw from a host call is
/// raised as an exception in `runtime`, and an exception that leaves the
/// invocation is thrown to JavaScript.
pub(super) fn with_dispatch<T>(
    agent: &mut Agent,
    bindings: PrivateArray,
    runtime: &Runtime,
    linking: bool,
    execute: impl FnOnce(&mut TracingHostDispatch<'_>) -> Result<T, ExecutionError>,
) -> JsResult<T> {
    let mut failure = None;
    let result = execute(&mut |target, arguments, results, roots| {
        with_reference_roots(agent, roots, |agent| {
            dispatch(agent, bindings, target, arguments, results)
        })
        .map_err(|error| {
            match error {
                Abrupt::Throw(value) => runtime.raise(exception::from_js(agent, value)),
                error => failure = Some(error),
            }
            HostTrap
        })
    });
    match (result, failure) {
        (Err(error), _) if error.kind == ExecutionErrorKind::Cancelled => Err(Abrupt::Cancelled),
        (_, Some(failure)) => Err(failure),
        (Err(error), None) if error.kind == ExecutionErrorKind::UncaughtException => {
            match runtime.take_exception() {
                Some(thrown) => Err(Abrupt::Throw(exception::to_js(agent, thrown)?)),
                None => Err(execution_error(agent, error, linking)),
            }
        }
        (result, None) => result.map_err(|error| execution_error(agent, error, linking)),
    }
}

pub(super) fn invoke(
    agent: &mut Agent,
    instance: Value,
    runtime: &Runtime,
    function: u32,
    arguments: &[HostValue],
) -> JsResult<Vec<HostValue>> {
    let record = instance_record(agent, instance)?;
    let bindings = PrivateArray::from_value(record.get(agent, 0)?).expect("function bindings");
    let token = agent.cancellation().unwrap_or_default();
    let extended = runtime.function_type_at(function).is_some_and(|sig| {
        !sig.params
            .iter()
            .chain(&sig.results)
            .copied()
            .all(HostValue::supports)
    });
    with_dispatch(agent, bindings, runtime, false, |dispatch| {
        if extended {
            runtime.invoke_function_extended(function, arguments, &token, Some(dispatch))
        } else {
            runtime.invoke_function_with_reference_roots(function, arguments, &token, dispatch)
        }
    })
}

pub(super) fn with_reference_roots<T>(
    agent: &mut Agent,
    roots: &mut dyn Iterator<Item = ReferenceRoot>,
    operation: impl FnOnce(&mut Agent) -> JsResult<T>,
) -> JsResult<T> {
    let Some(first) = roots.next() else {
        return operation(agent);
    };
    // Private array writes do not enter script. Install the roots before
    // making the host call, which may collect or reenter Wasm.
    let values = PrivateArray::new(agent, &[])?;
    with_root(agent, values.value(), |agent| {
        for (index, reference) in std::iter::once(first).chain(roots).enumerate() {
            agent.check_native_work()?;
            let index = u32::try_from(index).map_err(|_| OutOfMemory)?;
            values.set(agent, index, root_value(reference))?;
        }
        operation(agent)
    })
}

fn dispatch(
    agent: &mut Agent,
    bindings: PrivateArray,
    target: HostCall<'_>,
    arguments: &[HostValue],
    results: &mut [HostValue],
) -> JsResult<()> {
    with_page(agent, |agent, page| {
        agent.check_native_work()?;
        let depth = page.wasm_call_depth.get();
        if depth >= MAX_HOST_DEPTH {
            return Err(agent.throw(
                rustic_js::runtime::ErrorKind::RangeError,
                "WebAssembly host call depth exceeded",
            ));
        }
        page.wasm_call_depth.set(depth + 1);
        let result = match target {
            HostCall::Import(index) => invoke_binding(agent, bindings, index, arguments, results),
            HostCall::Indirect { address, expected } => {
                let owner = owner_value(address.owner().expect("host-linked function owner"));
                with_root(agent, owner, |agent| {
                    let runtime = find(agent, owner).expect("rooted function owner");
                    let actual = runtime
                        .function_type_at(address.index())
                        .expect("function signature");
                    agent.spend_native_work(
                        (expected.params.len() + expected.results.len()) as u64,
                    )?;
                    if actual != expected {
                        return Err(wasm_error(
                            agent,
                            RUNTIME_ERROR,
                            "indirect function type mismatch",
                        ));
                    }
                    let values = invoke(agent, owner, &runtime, address.index(), arguments)?;
                    results.copy_from_slice(&values);
                    Ok(())
                })
            }
        };
        page.wasm_call_depth.set(depth);
        result
    })
}

fn invoke_binding(
    agent: &mut Agent,
    bindings: PrivateArray,
    index: usize,
    arguments: &[HostValue],
    results: &mut [HostValue],
) -> JsResult<()> {
    let function = bindings.get(agent, u32::try_from(index).map_err(|_| OutOfMemory)?)?;
    if let Some(record) = function_record(agent, function)? {
        let (instance, function) = function_parts(agent, record)?;
        let runtime = find(agent, instance).expect("imported Wasm function owner");
        let values = invoke(agent, instance, &runtime, function, arguments)?;
        results.copy_from_slice(&values);
        return Ok(());
    }

    agent.with_host_memory(std::mem::size_of_val(arguments), |agent| {
        let mut args = Vec::new();
        args.try_reserve_exact(arguments.len())
            .map_err(|_| OutOfMemory)?;
        for &value in arguments {
            agent.check_native_work()?;
            args.push(to_js_value(agent, value)?);
        }
        let value = agent.call(function, Value::UNDEFINED, &args)?;
        match results {
            [] => Ok(()),
            [result] => {
                *result = to_host_value(agent, value, result.value_type())?;
                Ok(())
            }
            results => with_root(agent, value, |agent| convert_results(agent, value, results)),
        }
    })
}

fn convert_results(agent: &mut Agent, value: Value, results: &mut [HostValue]) -> JsResult<()> {
    let items = PrivateArray::new(agent, &[])?;
    with_root(agent, items.value(), |agent| {
        let key = PropertyKey::Symbol(agent.symbols.iterator);
        let Some(method) = agent.get_method(value, key)? else {
            return agent.type_error("WebAssembly callback result must be iterable");
        };
        // IteratorToList completes before checking the count or coercing any
        // item. Retain at most the expected items and keep counting to detect
        // excess values, bounded by the host work budget.
        let mut count = 0usize;
        agent.iterate_values_with_method(value, method, |agent, value| {
            agent.check_native_work()?;
            if count < results.len() {
                items.set(agent, u32::try_from(count).map_err(|_| OutOfMemory)?, value)?;
            }
            count += 1;
            if count >= MAX_RESULT_ITERATIONS {
                return Err(wasm_error(
                    agent,
                    RUNTIME_ERROR,
                    "WebAssembly callback iterator exceeds its work limit",
                ));
            }
            Ok(true)
        })?;
        if count != results.len() {
            return agent.type_error("WebAssembly callback returned the wrong number of values");
        }
        for (index, result) in results.iter_mut().enumerate() {
            let value = items.get(agent, u32::try_from(index).map_err(|_| OutOfMemory)?)?;
            *result = to_host_value(agent, value, result.value_type())?;
        }
        Ok(())
    })
}

pub(super) fn function_address(agent: &mut Agent, value: Value) -> JsResult<FunctionAddress> {
    let Some(record) = function_record(agent, value)? else {
        return agent.type_error("WebAssembly function references must be Wasm functions or null");
    };
    let (instance, function) = function_parts(agent, record)?;
    let owner = instance::function_owner(instance).ok_or(OutOfMemory)?;
    Ok(FunctionAddress::owned(owner, function))
}

const GC_OBJECT: &str = "WebAssembly.GCObject";
const EXN_REF: &str = "WebAssembly.ExnRef";

pub(super) fn find_gc_object(agent: &Agent, value: Value) -> Option<GcObject> {
    agent
        .host_state::<GcObject>(value.as_object()?, GC_OBJECT)
        .map(|handle| *handle)
}

pub(super) fn find_exn_ref(agent: &Agent, value: Value) -> Option<u32> {
    agent
        .host_state::<u32>(value.as_object()?, EXN_REF)
        .map(|id| *id)
}

pub(super) fn as_i31(value: Value) -> Option<u32> {
    let number = value.as_number()?;
    if !number.is_finite() || number.trunc() != number {
        return None;
    }
    const MIN_I31: f64 = -(1 << 30) as f64;
    const MAX_I31: f64 = ((1 << 30) - 1) as f64;
    if !(MIN_I31..=MAX_I31).contains(&number) {
        return None;
    }
    Some((number as i32 as u32) & 0x7fff_ffff)
}

pub(super) fn null_reference(heap_type: i64) -> Reference {
    match heap_type {
        -16 | -13 | 0.. => Reference::NullFunction,
        -17 | -14 => Reference::NullExtern,
        -23 | -12 => Reference::NullException,
        -22..=-18 | -15 => Reference::NullAny,
        _ => Reference::NullAny,
    }
}

fn wrap_gc_object(agent: &mut Agent, object: GcObject) -> JsResult<Value> {
    if let Some(existing) = with_page(agent, |agent, page| {
        Ok(page.wasm_jobs.get_gc_handle(agent, object))
    })? {
        return Ok(existing);
    }
    let id = agent.new_host_state(
        GC_OBJECT,
        agent.intrinsics.object_prototype,
        object,
        size_of::<GcObject>(),
    )?;
    let wrapper = Value::object(id);
    with_root(agent, wrapper, |agent| {
        agent.set_prototype_of(id, None)?;
        agent.prevent_extensions(id)?;
        with_page(agent, |agent, page| {
            page.wasm_jobs.put_gc_handle(agent, object, wrapper)
        })?;
        Ok(wrapper)
    })
}

fn wrap_exn_ref(agent: &mut Agent, exn_id: u32) -> JsResult<Value> {
    if let Some(existing) = with_page(agent, |agent, page| {
        Ok(page.wasm_jobs.get_exn_handle(agent, exn_id))
    })? {
        return Ok(existing);
    }
    let id = agent.new_host_state(
        EXN_REF,
        agent.intrinsics.object_prototype,
        exn_id,
        size_of::<u32>(),
    )?;
    let wrapper = Value::object(id);
    with_root(agent, wrapper, |agent| {
        agent.set_prototype_of(id, None)?;
        agent.prevent_extensions(id)?;
        with_page(agent, |agent, page| {
            page.wasm_jobs.put_exn_handle(agent, exn_id, wrapper)
        })?;
        Ok(wrapper)
    })
}

/// Convert a JavaScript value to a validated WebAssembly 3.0 boundary type
/// (`ToWebAssemblyValue`).
pub(super) fn to_host_value(agent: &mut Agent, value: Value, ty: ValueType) -> JsResult<HostValue> {
    Ok(match ty {
        ValueType::Ref {
            nullable,
            heap_type,
        } => {
            if value == Value::NULL {
                if !nullable {
                    return agent.type_error(
                        "null cannot be converted to a non-nullable WebAssembly reference",
                    );
                }
                return Ok(HostValue::Ref(null_reference(heap_type)));
            }
            let reference = match heap_type {
                // funcref
                -16 => Reference::Function(function_address(agent, value)?),
                // externref
                -17 => {
                    if let Some(object) = find_gc_object(agent, value) {
                        Reference::Externalized(AnyReference::Object(object))
                    } else {
                        Reference::Extern(ExternalReference::new(value.host_identity()))
                    }
                }
                // anyref
                -18 => {
                    if let Some(object) = find_gc_object(agent, value) {
                        Reference::Any(AnyReference::Object(object))
                    } else if let Some(bits) = as_i31(value) {
                        Reference::Any(AnyReference::I31(bits))
                    } else {
                        Reference::Any(AnyReference::Host(ExternalReference::new(
                            value.host_identity(),
                        )))
                    }
                }
                // eqref
                -19 => {
                    if let Some(object) = find_gc_object(agent, value) {
                        Reference::Any(AnyReference::Object(object))
                    } else if let Some(bits) = as_i31(value) {
                        Reference::Any(AnyReference::I31(bits))
                    } else {
                        return agent.type_error(
                            "WebAssembly eqref value must be a GC reference, i31 integer, or null",
                        );
                    }
                }
                // i31ref
                -20 => {
                    if let Some(bits) = as_i31(value) {
                        Reference::Any(AnyReference::I31(bits))
                    } else {
                        return agent.type_error(
                            "WebAssembly i31ref value must be a signed 31-bit integer or null",
                        );
                    }
                }
                // structref | arrayref
                -21 | -22 => {
                    if let Some(object) = find_gc_object(agent, value) {
                        Reference::Any(AnyReference::Object(object))
                    } else {
                        return agent.type_error("WebAssembly GC reference expected");
                    }
                }
                // exnref
                -23 => {
                    if let Some(exn_id) = find_exn_ref(agent, value) {
                        Reference::Exception(exn_id)
                    } else {
                        return agent.type_error("WebAssembly exnref value expected");
                    }
                }
                // Bottom types: nullref (-15), nullexternref (-14), nullfuncref (-13), nullexnref (-12)
                -15..=-12 => {
                    return agent.type_error("WebAssembly bottom reference type only accepts null");
                }
                // Concrete type index (function, struct, or array)
                0.. => {
                    if function_record(agent, value)?.is_some() {
                        Reference::Function(function_address(agent, value)?)
                    } else if let Some(object) = find_gc_object(agent, value) {
                        Reference::Any(AnyReference::Object(object))
                    } else {
                        return agent.type_error("invalid WebAssembly concrete reference value");
                    }
                }
                _ => return agent.type_error("unsupported WebAssembly reference type"),
            };
            HostValue::Ref(reference)
        }
        ty => HostValue::Number(to_wasm(agent, value, ty)?),
    })
}

/// Convert a WebAssembly 3.0 boundary value to a JavaScript value (`ToJSValue`).
pub(super) fn to_js_value(agent: &mut Agent, value: HostValue) -> JsResult<Value> {
    match value {
        HostValue::Number(value) => to_js(agent, value),
        HostValue::Ref(reference) => match reference {
            Reference::NullFunction
            | Reference::NullExtern
            | Reference::NullAny
            | Reference::NullException => Ok(Value::NULL),
            Reference::Function(address) => {
                table::read_shared(agent, TableEntry::Function(address))
            }
            Reference::Extern(reference) => Ok(Value::from_host_identity(reference.identity())),
            Reference::Any(any) | Reference::Externalized(any) => match any {
                AnyReference::Host(reference) => {
                    Ok(Value::from_host_identity(reference.identity()))
                }
                AnyReference::I31(bits) => {
                    let signed = ((bits as i32) << 1) >> 1;
                    Ok(Value::number(f64::from(signed)))
                }
                AnyReference::Object(object) => wrap_gc_object(agent, object),
            },
            Reference::Exception(id) => wrap_exn_ref(agent, id),
        },
    }
}
