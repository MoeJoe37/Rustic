use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
};

use super::exception;
use super::gc::{self, Heap};
use super::memory::MemoryPool;
use super::table::{ActiveElements, Tables};
use super::*;
use crate::types::CanonicalTypeId;
use crate::validate::numeric::memory_access;
use crate::{Declarations, Immediate, ImportType};

#[derive(Default)]
pub(super) struct State<'bytes> {
    pub(super) globals: Vec<GlobalSlot>,
    pub(super) tables: Tables,
    pub(super) has_host_references: Cell<bool>,
    pub(super) function_owner: Option<NonZeroU32>,
    pub(super) memories: Vec<LinearMemory>,
    /// Tag identities in the tag index space: imports, then local tags.
    pub(super) tags: Vec<ExceptionTag>,
    /// An uncaught exception for the host, or one the host raised.
    pub(super) pending: RefCell<Option<ThrownException>>,
    /// Structs and arrays this instance allocated.
    pub(super) heap: Rc<RefCell<Heap>>,
    data: Vec<Cow<'bytes, [u8]>>,
}

/// A thread-confined global cell shared with a host or other instances.
/// The embedder traces any host identities in a reachable cell.
#[derive(Clone, Debug)]
pub struct SharedGlobal(Rc<GlobalCell>);

#[derive(Debug)]
struct GlobalCell {
    value: Cell<HostValue>,
    ty: GlobalType,
    canonical_heap: Option<CanonicalTypeId>,
}

impl Drop for GlobalCell {
    fn drop(&mut self) {
        exception::unpin_slot(self.value.get());
    }
}

impl SharedGlobal {
    /// Allocate an independent global with the type of its initial value.
    pub fn new(value: HostValue, mutable: bool) -> Self {
        exception::pin_slot(value);
        Self(Rc::new(GlobalCell {
            value: Cell::new(value),
            ty: GlobalType {
                value_type: value.value_type(),
                mutable,
            },
            canonical_heap: None,
        }))
    }

    pub(super) fn new_typed(
        value: HostValue,
        ty: GlobalType,
        canonical_heap: Option<CanonicalTypeId>,
    ) -> Self {
        exception::pin_slot(value);
        Self(Rc::new(GlobalCell {
            value: Cell::new(value),
            ty,
            canonical_heap,
        }))
    }

    /// Heap bytes retained by one cell, including its reference counts.
    pub const fn storage_bytes() -> usize {
        size_of::<GlobalCell>() + 2 * size_of::<usize>()
    }

    /// Read the type and mutability of the cell.
    pub fn ty(&self) -> GlobalType {
        self.0.ty
    }

    /// The canonical heap type identity when this global holds a concrete
    /// reference type.
    pub fn canonical_heap_type(&self) -> Option<CanonicalTypeId> {
        self.0.canonical_heap
    }

    /// Read the current value.
    pub fn get(&self) -> HostValue {
        self.0.value.get()
    }

    /// Replace the value if the cell is mutable and the type matches.
    pub fn set(&self, value: HostValue) -> bool {
        let ty = self.ty();
        if !ty.mutable || ty.value_type != value.value_type() {
            return false;
        }
        self.write_validated(value);
        true
    }

    /// Write a guest-validated value, updating exception reference pins.
    pub(super) fn write_validated(&self, value: HostValue) {
        let previous = self.0.value.replace(value);
        exception::pin_slot(value);
        exception::unpin_slot(previous);
    }
}

/// A shared WebAssembly global restricted to numeric values.
#[derive(Clone, Debug)]
pub struct NumericGlobal(SharedGlobal);

impl NumericGlobal {
    /// Allocate a numeric global with the type of its initial value.
    pub fn new(value: Value, mutable: bool) -> Self {
        Self(SharedGlobal::new(HostValue::Number(value), mutable))
    }

    /// Heap bytes retained by one cell, including its reference counts.
    pub const fn storage_bytes() -> usize {
        SharedGlobal::storage_bytes()
    }

    /// Read the numeric type and mutability.
    pub fn ty(&self) -> GlobalType {
        self.0.ty()
    }

    /// Read the current number.
    pub fn get(&self) -> Value {
        self.0.get().number()
    }

    /// Replace the number if the global is mutable and the number type matches.
    pub fn set(&self, value: Value) -> bool {
        self.0.set(HostValue::Number(value))
    }
}

pub(super) enum GlobalSlot {
    Local { ty: GlobalType, value: Slot },
    Shared(SharedGlobal),
}

impl GlobalSlot {
    pub(super) fn ty(&self) -> GlobalType {
        match self {
            Self::Local { ty, .. } => *ty,
            Self::Shared(global) => global.ty(),
        }
    }

    pub(super) fn value(&self) -> Slot {
        match self {
            Self::Local { value, .. } => *value,
            Self::Shared(global) => global.get(),
        }
    }

    pub(super) fn write_guest(&mut self, value: Slot) {
        match self {
            Self::Local { value: slot, .. } => *slot = value,
            Self::Shared(global) => global.write_validated(value),
        }
    }

    pub(super) fn share(&mut self, heap: &Heap) -> SharedGlobal {
        match self {
            Self::Shared(global) => global.clone(),
            Self::Local { ty, value } => {
                let canon = match ty.value_type {
                    ValueType::Ref {
                        heap_type: h @ 0.., ..
                    } => heap.types().canonical_id(h as u32),
                    _ => None,
                };
                let global = SharedGlobal::new_typed(*value, *ty, canon);
                *self = Self::Shared(global.clone());
                global
            }
        }
    }

    pub(super) fn share_numeric(&mut self, heap: &Heap) -> Option<NumericGlobal> {
        is_numeric(self.ty().value_type).then(|| NumericGlobal(self.share(heap)))
    }
}

pub(super) struct Transfer {
    pub(super) destination: u64,
    pub(super) source: u64,
    pub(super) size: u64,
}

type ActiveData<'input> = (u32, Range<usize>, &'input [u8]);

pub(super) struct Initializers<'input> {
    elements: ActiveElements,
    data: Vec<ActiveData<'input>>,
    data_trap: Option<ExecutionError>,
}

impl Initializers<'_> {
    pub(super) fn apply(
        self,
        state: &State<'_>,
        cancellation: &CancellationToken,
    ) -> Result<(), ExecutionError> {
        if cancellation.is_cancelled() {
            return Err(error(0, Fault::Cancelled));
        }
        self.elements.apply(&state.tables)?;
        for (target, range, bytes) in self.data {
            state.memories[target as usize].write(|memory| memory[range].copy_from_slice(bytes));
        }
        self.data_trap.map_or(Ok(()), Err)
    }
}

impl<'bytes> State<'bytes> {
    /// Run bounded iterative mark-sweep collection over this instance's GC
    /// heap using all persistent state roots plus active frame slots.
    pub(super) fn collect_garbage(&self, locals: &[Slot], operands: &[Slot]) -> usize {
        self.collect_garbage_with_hooks(locals, operands, |_| {}, |_| {})
    }

    /// Run bounded iterative mark-sweep collection with extra host-supplied
    /// roots and a sweep finalizer hook.
    pub(super) fn collect_garbage_with_hooks(
        &self,
        locals: &[Slot],
        operands: &[Slot],
        extra_roots: impl FnOnce(&mut dyn FnMut(HostValue)),
        on_sweep: impl FnMut(GcObject),
    ) -> usize {
        let mut heap = self.heap.borrow_mut();
        heap.collect_garbage_with(
            |roots| {
                for &slot in locals {
                    roots.mark_slot(slot);
                }
                for &slot in operands {
                    roots.mark_slot(slot);
                }
                for global in &self.globals {
                    roots.mark_slot(global.value());
                }
                self.tables.mark_gc_roots(roots);
                if let Some(pending) = self.pending.borrow().as_ref() {
                    for &slot in &pending.values {
                        roots.mark_slot(slot);
                    }
                }
                extra_roots(&mut |slot| roots.mark_slot(slot));
            },
            on_sweep,
        )
    }

    pub(super) fn register_function_types(
        &self,
        imports: &[BoundFunction<'_>],
        functions: &[PreparedFunction<'_>],
    ) -> Result<(), ExecutionError> {
        let Some(owner) = self.function_owner else {
            return Ok(());
        };
        let heap = self.heap.borrow();
        let Some(heap_id) = heap.id() else {
            return Ok(());
        };
        let total = imports.len() + functions.len();
        let mut canons = Vec::new();
        canons
            .try_reserve_exact(total)
            .map_err(|_| error(0, Fault::LimitExceeded))?;
        for import in imports {
            if let Some(canon) = heap.types().canonical_id(import.type_index) {
                canons.push(canon);
            }
        }
        for func in functions {
            if let Some(canon) = heap.types().canonical_id(func.function.type_index) {
                canons.push(canon);
            }
        }
        if canons.len() == total {
            gc::register_function_owner(owner, heap_id, canons);
        }
        Ok(())
    }

    pub(super) fn new<'input>(
        declarations: &Declarations<'input>,
        imports: InstanceImports<'_>,
        limits: InstanceLimits,
        budget: &mut Budget<'_>,
        mut retain_data: impl FnMut(
            &'input [u8],
            usize,
            &mut Budget<'_>,
        ) -> Result<Cow<'bytes, [u8]>, ExecutionError>,
    ) -> Result<(Self, Initializers<'input>), ExecutionError> {
        let InstanceImports {
            mut globals,
            mut shared_globals,
            memories: mut imported_memories,
            tables,
            function_owner,
            tags: mut imported_tags,
        } = imports;
        if !globals.is_empty() && !shared_globals.is_empty() {
            return Err(error(0, Fault::ImportTypeMismatch));
        }
        let heap = Heap::new_shared(declarations, function_owner, limits.gc_slots, budget)?;
        let mut state = Self {
            function_owner,
            heap,
            ..Default::default()
        };
        let stack_limit = limits.execution.values;
        for entry in &declarations.imports {
            let ImportType::Global(ty) = entry.value.ty else {
                continue;
            };
            budget.spend(entry.offset, 1)?;
            let global = if let Some((global, remaining)) = shared_globals.split_first() {
                shared_globals = remaining;
                global.clone()
            } else if let Some((global, remaining)) = globals.split_first() {
                globals = remaining;
                global.0.clone()
            } else {
                return Err(error(entry.offset, Fault::MissingImport));
            };
            let actual_ty = global.ty();
            let matched = actual_ty.mutable == ty.mutable
                && state.heap.borrow().types().matches_external(
                    actual_ty.value_type,
                    global.canonical_heap_type(),
                    ty.value_type,
                    ty.mutable,
                );
            if !matched {
                return Err(error(entry.offset, Fault::ImportTypeMismatch));
            }
            append(&mut state.globals, GlobalSlot::Shared(global), entry.offset)?;
        }
        if !globals.is_empty() || !shared_globals.is_empty() {
            return Err(error(0, Fault::ImportTypeMismatch));
        }
        for entry in &declarations.globals {
            budget.spend(entry.offset, 1)?;
            let value = constant(
                &Constants {
                    globals: &state.globals,
                    function_owner,
                    heap: &state.heap,
                    stack_limit,
                },
                &entry.value.initializer,
                budget,
            )?;
            append(
                &mut state.globals,
                GlobalSlot::Local {
                    ty: entry.value.ty,
                    value,
                },
                entry.offset,
            )?;
        }
        for entry in &declarations.imports {
            let ImportType::Memory(ty) = entry.value.ty else {
                continue;
            };
            budget.spend(entry.offset, 1)?;
            let Some((memory, remaining)) = imported_memories.split_first() else {
                return Err(error(entry.offset, Fault::MissingImport));
            };
            if !memory.matches(ty) {
                return Err(error(entry.offset, Fault::ImportTypeMismatch));
            }
            append(&mut state.memories, memory.clone(), entry.offset)?;
            imported_memories = remaining;
        }
        if !imported_memories.is_empty() {
            return Err(error(0, Fault::ImportTypeMismatch));
        }
        for entry in &declarations.imports {
            let ImportType::Tag(ty) = entry.value.ty else {
                continue;
            };
            let signature = &declarations.types[ty as usize].value;
            budget.spend(entry.offset, 1 + signature.params.len())?;
            let Some((tag, remaining)) = imported_tags.split_first() else {
                return Err(error(entry.offset, Fault::MissingImport));
            };
            let expected_canon = state.heap.borrow().types().canonical_id(ty);
            let matches = match (tag.canonical_type(), expected_canon) {
                (Some(actual), Some(expected)) => actual == expected,
                _ => tag.params() == signature.params.as_slice() && signature.results.is_empty(),
            };
            if !matches {
                return Err(error(entry.offset, Fault::ImportTypeMismatch));
            }
            append(&mut state.tags, tag.clone(), entry.offset)?;
            imported_tags = remaining;
        }
        if !imported_tags.is_empty() {
            return Err(error(0, Fault::ImportTypeMismatch));
        }
        for entry in &declarations.tags {
            let signature = &declarations.types[entry.value as usize].value;
            let canon = state.heap.borrow().types().canonical_id(entry.value);
            budget.spend(entry.offset, 1 + signature.params.len())?;
            append(
                &mut state.tags,
                ExceptionTag::with_canonical_type(&signature.params, canon),
                entry.offset,
            )?;
        }
        let pool = MemoryPool::new(limits.memory_bytes);
        for entry in &declarations.memories {
            let memory = LinearMemory::local(entry.value, &pool, entry.offset, budget)?;
            append(&mut state.memories, memory, entry.offset)?;
        }
        let (allocated_tables, active_elements) = Tables::new(
            declarations,
            &Constants {
                globals: &state.globals,
                function_owner,
                heap: &state.heap,
                stack_limit,
            },
            tables,
            limits,
            budget,
        )?;
        state.tables = allocated_tables;
        state.has_host_references.set(
            !tables.is_empty()
                || state
                    .globals
                    .iter()
                    .any(|global| !is_numeric(global.ty().value_type)),
        );
        let mut active_segments = Vec::new();
        let mut segment_trap = None;
        // A trapping element segment stops instantiation before data writes.
        for entry in declarations
            .data
            .iter()
            .filter(|_| active_elements.trap.is_none())
        {
            budget.spend(entry.offset, 1)?;
            let bytes = entry.value.bytes;
            let passive = if let Some(active) = &entry.value.active {
                let address = constant(
                    &Constants {
                        globals: &state.globals,
                        function_owner,
                        heap: &state.heap,
                        stack_limit,
                    },
                    &active.offset,
                    budget,
                )?
                .address();
                let memory = &state.memories[active.target as usize];
                let range = match checked_range(
                    memory.len(),
                    address,
                    bytes.len() as u64,
                    entry.offset,
                    Fault::MemoryOutOfBounds,
                ) {
                    Ok(range) => range,
                    Err(trap) => {
                        segment_trap = Some(trap);
                        break;
                    }
                };
                budget.spend(entry.offset, bytes.len())?;
                append(
                    &mut active_segments,
                    (active.target, range, bytes),
                    entry.offset,
                )?;
                Cow::Borrowed(&[][..])
            } else {
                retain_data(bytes, entry.offset, budget)?
            };
            append(&mut state.data, passive, entry.offset)?;
        }
        budget.spend(0, 0)?;
        Ok((
            state,
            Initializers {
                elements: active_elements,
                data: active_segments,
                data_trap: segment_trap,
            },
        ))
    }

    pub(super) fn size(&self, memory: u32) -> Value {
        let memory = &self.memories[memory as usize];
        memory.page_result(Some(memory.pages()))
    }

    pub(super) fn grow(
        &mut self,
        memory: u32,
        pages: u64,
        offset: usize,
        budget: &mut Budget<'_>,
    ) -> Result<Value, ExecutionError> {
        let memory = &self.memories[memory as usize];
        let old = memory.grow(pages, |work| budget.spend(offset, work))?;
        Ok(memory.page_result(old))
    }

    pub(super) fn access(
        &mut self,
        op: u8,
        memory: u32,
        address: u64,
        store: Option<Value>,
        offset: usize,
    ) -> Result<Option<Value>, ExecutionError> {
        let memory = &self.memories[memory as usize];
        let (_, alignment) = memory_access(op);
        let len = 1 << alignment;
        let range = checked_range(
            memory.len(),
            address,
            len as u64,
            offset,
            Fault::MemoryOutOfBounds,
        )?;
        let mut buffer = [0u8; 8];
        if let Some(value) = store {
            let bits = match value {
                Value::I32(value) => value as u32 as u64,
                Value::I64(value) => value as u64,
                Value::F32(bits) => u64::from(bits),
                Value::F64(bits) => bits,
                Value::V128(_) => unreachable!("scalar store"),
            };
            memory.write(|bytes| bytes[range].copy_from_slice(&bits.to_le_bytes()[..len]));
            return Ok(None);
        }
        memory.read(|bytes| buffer[..len].copy_from_slice(&bytes[range]));
        let bits = u64::from_le_bytes(buffer);
        let value = match op {
            0x28 | 0x2d | 0x2f => Value::I32(bits as i32),
            0x29 | 0x31 | 0x33 | 0x35 => Value::I64(bits as i64),
            0x2a => Value::F32(bits as u32),
            0x2b => Value::F64(bits),
            0x2c => Value::I32(i32::from(bits as i8)),
            0x2e => Value::I32(i32::from(bits as i16)),
            0x30 => Value::I64(i64::from(bits as i8)),
            0x32 => Value::I64(i64::from(bits as i16)),
            0x34 => Value::I64(i64::from(bits as i32)),
            _ => unreachable!("validated memory load"),
        };
        Ok(Some(value))
    }

    pub(super) fn init(
        &mut self,
        data: u32,
        memory: u32,
        transfer: Transfer,
        offset: usize,
        budget: &mut Budget<'_>,
    ) -> Result<(), ExecutionError> {
        let source = self.data[data as usize].as_ref();
        let destination = &self.memories[memory as usize];
        let (src, dst) = transfer.ranges(
            source.len(),
            destination.len(),
            offset,
            Fault::MemoryOutOfBounds,
        )?;
        budget.spend(offset, dst.len())?;
        destination.write(|bytes| bytes[dst].copy_from_slice(&source[src]));
        Ok(())
    }

    /// The bytes of a data segment; empty once dropped.
    pub(super) fn data_bytes(&self, data: u32) -> &[u8] {
        &self.data[data as usize]
    }

    pub(super) fn drop_data(&mut self, data: u32) {
        self.data[data as usize] = Cow::Borrowed(&[]);
    }

    pub(super) fn copy(
        &mut self,
        destination: u32,
        source: u32,
        transfer: Transfer,
        offset: usize,
        budget: &mut Budget<'_>,
    ) -> Result<(), ExecutionError> {
        let destination = &self.memories[destination as usize];
        let source = &self.memories[source as usize];
        let (src, dst) = transfer.ranges(
            source.len(),
            destination.len(),
            offset,
            Fault::MemoryOutOfBounds,
        )?;
        budget.spend(offset, dst.len())?;
        if destination.aliases(source) {
            destination.write(|bytes| bytes.copy_within(src, dst.start));
        } else {
            source.read(|input| {
                destination.write(|output| output[dst].copy_from_slice(&input[src]));
            });
        }
        Ok(())
    }

    pub(super) fn fill(
        &mut self,
        memory: u32,
        transfer: Transfer,
        offset: usize,
        budget: &mut Budget<'_>,
    ) -> Result<(), ExecutionError> {
        let memory = &self.memories[memory as usize];
        let range = checked_range(
            memory.len(),
            transfer.destination,
            transfer.size,
            offset,
            Fault::MemoryOutOfBounds,
        )?;
        budget.spend(offset, range.len())?;
        memory.write(|bytes| bytes[range].fill(transfer.source as u8));
        Ok(())
    }
}

/// What a constant expression may read and allocate in.
pub(super) struct Constants<'a> {
    pub(super) globals: &'a [GlobalSlot],
    pub(super) function_owner: Option<NonZeroU32>,
    pub(super) heap: &'a RefCell<Heap>,
    pub(super) stack_limit: usize,
}

pub(super) fn constant(
    scope: &Constants<'_>,
    instructions: &[Instruction],
    budget: &mut Budget<'_>,
) -> Result<Slot, ExecutionError> {
    let stack_limit = scope.stack_limit;
    let mut values = Vec::new();
    for instruction in instructions {
        let offset = instruction.offset;
        budget.spend(offset, 1)?;
        let value = match (instruction.opcode, &instruction.immediate) {
            (Opcode::Core(0x0b), _) => break,
            (Opcode::Core(0x23), Immediate::Index(index)) => scope.globals[*index as usize].value(),
            (Opcode::Core(0xd0), Immediate::HeapType(ty)) => Slot::Ref(Reference::null(*ty)),
            (Opcode::Core(0xd2), Immediate::Index(index)) => {
                Slot::Ref(FunctionAddress::reference(scope.function_owner, *index))
            }
            (Opcode::Gc(code), immediate) => {
                constant_gc(code, immediate, &mut values, scope.heap, offset, budget)?
            }
            (op, immediate) => Slot::Number(
                numeric::apply(op, immediate, &mut values).map_err(|kind| error(offset, kind))?,
            ),
        };
        if values.len() >= stack_limit {
            return Err(error(offset, Fault::LimitExceeded));
        }
        append(&mut values, value, offset)?;
    }
    Ok(values.pop().expect("validated constant expression"))
}

fn constant_gc(
    code: u32,
    immediate: &Immediate,
    values: &mut Vec<Slot>,
    heap: &RefCell<Heap>,
    offset: usize,
    budget: &mut Budget<'_>,
) -> Result<Slot, ExecutionError> {
    let mut pop = || values.pop().expect("validated constant operand");
    let mut heap = heap.borrow_mut();
    let reference = match (code, immediate) {
        (0 | 1, Immediate::Index(ty)) => {
            let fields = heap.struct_fields(*ty);
            budget.spend(offset, fields.len())?;
            heap.admit(fields.len() as u64, offset)?;
            let mut slots = Vec::new();
            slots
                .try_reserve_exact(fields.len())
                .map_err(|_| error(offset, Fault::LimitExceeded))?;
            if code == 0 {
                for field in fields.iter().rev() {
                    slots.push(gc::pack(field.storage, pop()));
                }
                slots.reverse();
            } else {
                slots.extend(fields.iter().map(|&field| gc::default(field)));
            }
            heap.allocate(*ty, slots, offset)?
        }
        (6 | 7, Immediate::Index(ty)) => {
            let count = u64::from(pop().i32() as u32);
            let field = heap.array_field(*ty);
            let value = if code == 6 {
                gc::pack(field.storage, pop())
            } else {
                gc::default(field)
            };
            let count = heap.admit(count, offset)?;
            budget.spend(offset, count)?;
            let mut slots = Vec::new();
            slots
                .try_reserve_exact(count)
                .map_err(|_| error(offset, Fault::LimitExceeded))?;
            slots.resize(count, value);
            heap.allocate(*ty, slots, offset)?
        }
        (8, Immediate::Indices(ty, count)) => {
            let field = heap.array_field(*ty);
            let count = heap.admit(u64::from(*count), offset)?;
            budget.spend(offset, count)?;
            let mut slots = Vec::new();
            slots
                .try_reserve_exact(count)
                .map_err(|_| error(offset, Fault::LimitExceeded))?;
            for _ in 0..count {
                slots.push(gc::pack(field.storage, pop()));
            }
            slots.reverse();
            heap.allocate(*ty, slots, offset)?
        }
        (26, _) => gc::internalize(pop().reference()),
        (27, _) => gc::externalize(pop().reference()),
        (28, _) => gc::i31(pop().i32()),
        _ => unreachable!("validated constant instruction"),
    };
    Ok(Slot::Ref(reference))
}

impl Transfer {
    pub(super) fn ranges(
        &self,
        source_len: usize,
        destination_len: usize,
        offset: usize,
        kind: Fault,
    ) -> Result<(Range<usize>, Range<usize>), ExecutionError> {
        Ok((
            checked_range(source_len, self.source, self.size, offset, kind)?,
            checked_range(destination_len, self.destination, self.size, offset, kind)?,
        ))
    }
}

pub(in crate::execute) fn checked_range(
    len: usize,
    address: u64,
    bytes: u64,
    offset: usize,
    kind: Fault,
) -> Result<Range<usize>, ExecutionError> {
    let end = address
        .checked_add(bytes)
        .filter(|&end| end <= len as u64)
        .ok_or_else(|| error(offset, kind))?;
    Ok(address as usize..end as usize)
}
