use super::*;
use crate::{BlockType, LocalGroup};

pub(super) fn function(
    context: &Context<'_, '_>,
    function: &Declaration<Function>,
    budget: &mut Budget<'_>,
) -> Result<(), ValidationError> {
    let signature = context.signature(function.value.type_index, function.offset)?;
    let locals = Locals::new(
        signature,
        &function.value.locals,
        context.types(),
        function.offset,
        budget,
    )?;
    let mut validator = Body {
        context,
        locals,
        visible_globals: context.globals.len(),
        returns: &signature.results,
        frames: Vec::new(),
        values: Vec::new(),
        initialized: Vec::new(),
        init_log: Vec::new(),
        budget,
        offset: function.offset,
    };
    if validator.locals.tracked {
        let count = validator.locals.count();
        validator.budget.spend(function.offset, count)?;
        let initialized = &mut validator.initialized;
        initialized
            .try_reserve_exact(count)
            .map_err(|_| error(function.offset, Fault::LimitExceeded))?;
        initialized.resize(count, false);
        initialized[..signature.params.len()].fill(true);
    }
    validator.open(FrameKind::Block, &[], &signature.results)?;
    for instruction in &function.value.instructions {
        validator.check(instruction)?;
    }
    Ok(())
}

pub(super) fn constant(
    context: &Context<'_, '_>,
    instructions: &[Instruction],
    ty: Ty,
    visible_globals: usize,
    budget: &mut Budget<'_>,
) -> Result<(), ValidationError> {
    let returns = [ty];
    let mut validator = Body {
        context,
        locals: Locals {
            params: &[],
            groups: Vec::new(),
            tracked: false,
        },
        visible_globals,
        returns: &returns,
        frames: Vec::new(),
        values: Vec::new(),
        initialized: Vec::new(),
        init_log: Vec::new(),
        budget,
        offset: instructions[0].offset,
    };
    validator.open(FrameKind::Block, &[], &returns)?;
    for instruction in instructions {
        validator.offset = instruction.offset;
        match (instruction.opcode, &instruction.immediate) {
            (Opcode::Core(0x23), Immediate::Index(index)) => {
                let global = validator.global(*index)?;
                if global.mutable {
                    return Err(error(instruction.offset, Fault::NonConstant));
                }
            }
            (
                Opcode::Core(0x0b | 0x41..=0x44 | 0x6a..=0x6c | 0x7c..=0x7e | 0xd0 | 0xd2)
                | Opcode::Simd(0x0c)
                | Opcode::Gc(0 | 1 | 6..=8 | 26..=28),
                _,
            ) => {}
            _ => return Err(error(instruction.offset, Fault::NonConstant)),
        }
        validator.check(instruction)?;
    }
    Ok(())
}

struct Locals<'a> {
    params: &'a [Ty],
    groups: Vec<(usize, Ty)>,
    /// Whether any declared local needs explicit initialization.
    tracked: bool,
}

impl<'a> Locals<'a> {
    fn new(
        signature: &'a FunctionType,
        groups: &[LocalGroup],
        types: usize,
        offset: usize,
        budget: &mut Budget<'_>,
    ) -> Result<Self, ValidationError> {
        let mut locals = Self {
            params: &signature.params,
            groups: Vec::new(),
            tracked: false,
        };
        let mut end = locals.params.len();
        if end > budget.limits.locals {
            return Err(error(offset, Fault::LimitExceeded));
        }
        for group in groups {
            budget.spend(offset, 1)?;
            declared_type(group.value_type, types, offset)?;
            end = end
                .checked_add(group.count as usize)
                .filter(|&count| count <= budget.limits.locals)
                .ok_or_else(|| error(offset, Fault::LimitExceeded))?;
            if group.count != 0 {
                locals.tracked |= !defaultable(group.value_type);
                append(&mut locals.groups, (end, group.value_type), offset)?;
            }
        }
        Ok(locals)
    }

    fn count(&self) -> usize {
        self.groups
            .last()
            .map_or(self.params.len(), |&(end, _)| end)
    }

    fn get(&self, index: u32, offset: usize) -> Result<Ty, ValidationError> {
        let index = index as usize;
        if let Some(&param) = self.params.get(index) {
            return Ok(param);
        }
        let group = self.groups.partition_point(|&(end, _)| end <= index);
        self.groups
            .get(group)
            .map(|&(_, ty)| ty)
            .ok_or_else(|| error(offset, Fault::InvalidIndex(IndexSpace::Local)))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameKind {
    Block,
    Loop,
    If,
    Else,
}

#[derive(Clone, Copy)]
struct Frame<'a> {
    kind: FrameKind,
    height: usize,
    unreachable: bool,
    params: &'a [Ty],
    results: &'a [Ty],
    /// Length of the initialization log when the frame opened.
    initialized: usize,
}

impl<'a> Frame<'a> {
    fn label(self) -> &'a [Ty] {
        if self.kind == FrameKind::Loop {
            self.params
        } else {
            self.results
        }
    }
}

struct Body<'a, 'context, 'bytes, 'budget, 'token> {
    context: &'a Context<'context, 'bytes>,
    locals: Locals<'a>,
    visible_globals: usize,
    returns: &'a [Ty],
    frames: Vec<Frame<'a>>,
    // None represents the polymorphic bottom type while typing dead code.
    values: Vec<Option<Ty>>,
    /// Which locals are set, when any local is non-defaultable.
    initialized: Vec<bool>,
    init_log: Vec<u32>,
    budget: &'budget mut Budget<'token>,
    offset: usize,
}

impl<'a> Body<'a, '_, '_, '_, '_> {
    fn check(&mut self, instruction: &'a Instruction) -> Result<(), ValidationError> {
        self.offset = instruction.offset;
        self.budget.spend(self.offset, 1)?;
        let op = instruction.opcode;
        let is_tail = matches!(op, Opcode::Core(0x12 | 0x13));
        match (op, &instruction.immediate) {
            (Opcode::Core(0x00), _) => self.make_unreachable(),
            (Opcode::Core(0x01), _) => {}
            (Opcode::Core(0x02..=0x04), Immediate::Block(signature)) => {
                let (params, results) = self.block_signature(signature)?;
                let kind = match op {
                    Opcode::Core(0x03) => FrameKind::Loop,
                    Opcode::Core(0x04) => {
                        self.pop(Ty::I32)?;
                        FrameKind::If
                    }
                    _ => FrameKind::Block,
                };
                self.open(kind, params, results)?;
            }
            (Opcode::Core(0x1f), Immediate::TryTable { block, catches }) => {
                let (params, results) = self.block_signature(block)?;
                for catch in catches {
                    self.budget.spend(self.offset, 1)?;
                    let payload: &[Ty] = match catch.tag {
                        Some(tag) => &self.context.tag(tag, self.offset)?.params,
                        None => &[],
                    };
                    let label = self.label(catch.label)?;
                    let produced = payload.len() + usize::from(catch.reference);
                    self.budget.spend(self.offset, produced)?;
                    let exception = Ty::Ref {
                        heap_type: -23,
                        nullable: false,
                    };
                    let matches = label.len() == produced
                        && payload
                            .iter()
                            .chain(catch.reference.then_some(&exception))
                            .zip(label)
                            .all(|(&actual, &expected)| {
                                matches_type(&self.context.canon, Some(actual), expected)
                            });
                    if !matches {
                        return Err(self.error(Fault::TypeMismatch));
                    }
                }
                self.open(FrameKind::Block, params, results)?;
            }
            (Opcode::Core(0x08), Immediate::Index(tag)) => {
                let tag = self.context.tag(*tag, self.offset)?;
                self.pop_types(&tag.params)?;
                self.make_unreachable();
            }
            (Opcode::Core(0x0a), _) => {
                self.pop(Ty::Ref {
                    heap_type: -23,
                    nullable: true,
                })?;
                self.make_unreachable();
            }
            (Opcode::Core(0x05), _) => {
                let frame = self.close()?;
                self.enter(FrameKind::Else, frame.params, frame.results)?;
            }
            (Opcode::Core(0x0b), _) => {
                let frame = self.close()?;
                if frame.kind == FrameKind::If
                    && !matches_values(
                        &self.context.canon,
                        frame.params,
                        frame.results,
                        self.offset,
                        self.budget,
                    )?
                {
                    return Err(self.error(Fault::InvalidSignature));
                }
                if !self.frames.is_empty() {
                    self.push_types(frame.results)?;
                }
            }
            (Opcode::Core(0x0c | 0x0d), Immediate::Index(depth)) => {
                let label = self.label(*depth)?;
                if op == Opcode::Core(0x0d) {
                    self.pop(Ty::I32)?;
                    self.pop_types(label)?;
                    self.push_types(label)?;
                } else {
                    self.pop_types(label)?;
                    self.make_unreachable();
                }
            }
            (Opcode::Core(0x0e), Immediate::BranchTable { targets, default }) => {
                self.pop(Ty::I32)?;
                let default_types = self.label(*default)?;
                for &depth in targets {
                    self.budget.spend(self.offset, 1)?;
                    let types = self.label(depth)?;
                    if types.len() != default_types.len() {
                        return Err(self.error(Fault::InvalidSignature));
                    }
                    self.check_tail(types)?;
                }
                self.pop_types(default_types)?;
                self.make_unreachable();
            }
            (Opcode::Core(0x0f), _) => {
                self.pop_types(self.returns)?;
                self.make_unreachable();
            }
            (Opcode::Core(0x10 | 0x12), Immediate::Index(function)) => {
                self.call(self.context.function(*function, self.offset)?, is_tail)?;
            }
            (Opcode::Core(0x11 | 0x13), Immediate::Indices(ty, table)) => {
                let table = self.context.table(*table, self.offset)?;
                if !matches_type(&self.context.canon, Some(table.element_type), FUNCREF) {
                    return Err(self.error(Fault::TypeMismatch));
                }
                self.pop(table.limits.address_type.value_type())?;
                self.call(self.context.signature(*ty, self.offset)?, is_tail)?;
            }
            (Opcode::Core(0x1a), _) => {
                self.pop_any()?;
            }
            (Opcode::Core(0x1b), _) => {
                self.pop(Ty::I32)?;
                let a = self.pop_any()?;
                let b = self.pop_any()?;
                if a.is_some_and(|t| b.is_some_and(|v| t != v))
                    || [a, b]
                        .into_iter()
                        .flatten()
                        .any(|t| matches!(t, Ty::Ref { .. }))
                {
                    return Err(self.error(Fault::TypeMismatch));
                }
                self.push(a.or(b))?;
            }
            (Opcode::Core(0x1c), Immediate::Select(types)) => {
                let [ty] = types.as_slice() else {
                    return Err(self.error(Fault::InvalidSignature));
                };
                declared_type(*ty, self.context.types(), self.offset)?;
                self.effect(&[*ty, *ty, Ty::I32], &[*ty])?;
            }
            (Opcode::Core(0x20..=0x22), Immediate::Index(local)) => {
                let ty = self.locals.get(*local, self.offset)?;
                let index = *local as usize;
                if !defaultable(ty) && index >= self.locals.params.len() {
                    if op == Opcode::Core(0x20) {
                        if !self.initialized[index] {
                            return Err(self.error(Fault::UninitializedLocal));
                        }
                    } else if !self.initialized[index] {
                        self.initialized[index] = true;
                        append(&mut self.init_log, *local, self.offset)?;
                    }
                }
                match op {
                    Opcode::Core(0x20) => self.push(Some(ty))?,
                    Opcode::Core(0x21) => self.pop(ty)?,
                    _ => self.effect(&[ty], &[ty])?,
                }
            }
            (Opcode::Core(0x23 | 0x24), Immediate::Index(global)) => {
                let global = self.global(*global)?;
                if op == Opcode::Core(0x23) {
                    self.push(Some(global.value_type))?;
                } else if global.mutable {
                    self.pop(global.value_type)?;
                } else {
                    return Err(self.error(Fault::ImmutableGlobal));
                }
            }
            (Opcode::Core(0x25 | 0x26), Immediate::Index(table)) => {
                let table = self.context.table(*table, self.offset)?;
                let address = table.limits.address_type.value_type();
                let ty = table.element_type;
                if op == Opcode::Core(0x25) {
                    self.effect(&[address], &[ty])?;
                } else {
                    self.pop_types(&[address, ty])?;
                }
            }
            (
                Opcode::Core(code @ 0x28..=0x3e),
                Immediate::Memory {
                    memory,
                    alignment,
                    offset,
                },
            ) => {
                let address = self.context.memory(*memory, self.offset)?;
                let (ty, natural_alignment) = numeric::memory_access(code);
                if *alignment > natural_alignment
                    || (address == Ty::I32 && *offset > u64::from(u32::MAX))
                {
                    return Err(self.error(Fault::InvalidLimits));
                }
                if code < 0x36 {
                    self.effect(&[address], &[ty])?;
                } else {
                    self.pop_types(&[address, ty])?;
                }
            }
            (Opcode::Core(0x3f | 0x40), Immediate::Index(memory)) => {
                let address = self.context.memory(*memory, self.offset)?;
                if op == Opcode::Core(0x40) {
                    self.pop(address)?;
                }
                self.push(Some(address))?;
            }
            (Opcode::Core(0xd0), Immediate::HeapType(heap_type)) => {
                let ty = Ty::Ref {
                    heap_type: *heap_type,
                    nullable: true,
                };
                declared_type(ty, self.context.types(), self.offset)?;
                self.push(Some(ty))?;
            }
            (Opcode::Core(0xd1 | 0xd4), _) => {
                let reference = self.pop_any()?;
                if reference.is_some_and(|ty| !matches!(ty, Ty::Ref { .. })) {
                    return Err(self.error(Fault::TypeMismatch));
                }
                if op == Opcode::Core(0xd1) {
                    self.push(Some(Ty::I32))?;
                } else {
                    let narrowed = match reference {
                        Some(Ty::Ref { heap_type, .. }) => Some(Ty::Ref {
                            heap_type,
                            nullable: false,
                        }),
                        _ => None,
                    };
                    self.push(narrowed)?;
                }
            }
            (Opcode::Core(0x14 | 0x15), Immediate::Index(ty)) => {
                let signature = self.context.signature(*ty, self.offset)?;
                self.pop(Ty::Ref {
                    heap_type: i64::from(*ty),
                    nullable: true,
                })?;
                self.call(signature, op == Opcode::Core(0x15))?;
            }
            (Opcode::Core(0xd5), Immediate::Index(depth)) => {
                let reference = self.pop_reference()?;
                let label = self.label(*depth)?;
                self.pop_types(label)?;
                self.push_types(label)?;
                self.push(reference.map(|heap_type| Ty::Ref {
                    heap_type,
                    nullable: false,
                }))?;
            }
            (Opcode::Core(0xd6), Immediate::Index(depth)) => {
                let label = self.label(*depth)?;
                let Some((&last, rest)) = label.split_last() else {
                    return Err(self.error(Fault::TypeMismatch));
                };
                let reference = self.pop_reference()?.map(|heap_type| Ty::Ref {
                    heap_type,
                    nullable: false,
                });
                if !matches_type(&self.context.canon, reference, last) {
                    return Err(self.error(Fault::TypeMismatch));
                }
                self.pop_types(rest)?;
                self.push_types(rest)?;
            }
            (Opcode::Core(0xd2), Immediate::Index(function)) => {
                if !*index(
                    &self.context.referenced_functions,
                    *function,
                    IndexSpace::Function,
                    self.offset,
                )? {
                    return Err(self.error(Fault::UndeclaredFunction));
                }
                let ty = self.context.function_types[*function as usize];
                self.push(Some(Ty::Ref {
                    heap_type: i64::from(ty),
                    nullable: false,
                }))?;
            }
            (Opcode::Misc(8..=17), immediate) => self.bulk(op, immediate)?,
            (Opcode::Gc(code), immediate) => self.gc(code, immediate)?,
            (Opcode::Core(0xd3), _) => {
                let eq = Ty::Ref {
                    heap_type: crate::types::EQ,
                    nullable: true,
                };
                self.effect(&[eq, eq], &[Ty::I32])?;
            }
            (
                Opcode::Simd(code),
                Immediate::Memory {
                    memory,
                    alignment,
                    offset,
                },
            )
            | (
                Opcode::Simd(code),
                Immediate::MemoryLane {
                    memory,
                    alignment,
                    offset,
                    ..
                },
            ) => {
                let address = self.context.memory(*memory, self.offset)?;
                let Some((kind, natural, lanes)) = numeric::simd_memory(code) else {
                    return Err(self.error(Fault::UnsupportedInstruction));
                };
                if *alignment > natural || (address == Ty::I32 && *offset > u64::from(u32::MAX)) {
                    return Err(self.error(Fault::InvalidLimits));
                }
                let lane = match instruction.immediate {
                    Immediate::MemoryLane { lane, .. } => lane,
                    _ => 0,
                };
                if lane >= lanes.max(1) {
                    return Err(self.error(Fault::InvalidLane));
                }
                match kind {
                    numeric::SimdMemory::Load => self.effect(&[address], &[Ty::V128])?,
                    numeric::SimdMemory::Store | numeric::SimdMemory::StoreLane => {
                        self.pop_types(&[address, Ty::V128])?;
                    }
                    numeric::SimdMemory::LoadLane => {
                        self.effect(&[address, Ty::V128], &[Ty::V128])?;
                    }
                }
            }
            (Opcode::Simd(code), Immediate::Lane(lane)) => {
                if *lane >= numeric::simd_lanes(code) {
                    return Err(self.error(Fault::InvalidLane));
                }
                let (params, result) = numeric::simd_effect(code).expect("lane instruction");
                self.effect(params, &[result])?;
            }
            (Opcode::Simd(0x0d), Immediate::Shuffle(lanes)) => {
                if lanes.iter().any(|&lane| lane >= 32) {
                    return Err(self.error(Fault::InvalidLane));
                }
                self.effect(&[Ty::V128, Ty::V128], &[Ty::V128])?;
            }
            (Opcode::Atomic(0x03), Immediate::None) => {}
            (
                Opcode::Atomic(code),
                Immediate::Memory {
                    memory,
                    alignment,
                    offset,
                },
            ) => {
                let address = self.context.memory(*memory, self.offset)?;
                let Some((ty, natural, kind)) = numeric::atomic_access(code) else {
                    return Err(self.error(Fault::UnsupportedInstruction));
                };
                if address == Ty::I32 && *offset > u64::from(u32::MAX) {
                    return Err(self.error(Fault::InvalidLimits));
                }
                if *alignment != natural {
                    return Err(self.error(Fault::AtomicAlignment));
                }
                match kind {
                    numeric::AtomicKind::Notify => self.effect(&[address, Ty::I32], &[Ty::I32])?,
                    numeric::AtomicKind::Wait => {
                        self.effect(&[address, ty, Ty::I64], &[Ty::I32])?;
                    }
                    numeric::AtomicKind::Load => self.effect(&[address], &[ty])?,
                    numeric::AtomicKind::Store => self.pop_types(&[address, ty])?,
                    numeric::AtomicKind::Rmw(_) => self.effect(&[address, ty], &[ty])?,
                    numeric::AtomicKind::CompareExchange => {
                        self.effect(&[address, ty, ty], &[ty])?;
                    }
                }
            }
            _ => match numeric::effect(op) {
                Some((params, result)) => self.effect(params, &[result])?,
                None => return Err(self.error(Fault::UnsupportedInstruction)),
            },
        }
        Ok(())
    }

    fn concrete(ty: u32, nullable: bool) -> Ty {
        Ty::Ref {
            heap_type: i64::from(ty),
            nullable,
        }
    }

    fn pop_ref_type(&mut self) -> Result<Option<(bool, i64)>, ValidationError> {
        match self.pop_any()? {
            None => Ok(None),
            Some(Ty::Ref {
                heap_type,
                nullable,
            }) => Ok(Some((nullable, heap_type))),
            Some(_) => Err(self.error(Fault::TypeMismatch)),
        }
    }

    /// A cast target must be in the same hierarchy as the operand.
    fn cast_operand(&mut self, target: i64) -> Result<Option<(bool, i64)>, ValidationError> {
        let types = &self.context.canon;
        let Some(top) = types.top_heap(target) else {
            return Err(self.error(Fault::UnsupportedType));
        };
        declared_type(
            Ty::Ref {
                heap_type: target,
                nullable: true,
            },
            self.context.types(),
            self.offset,
        )?;
        let operand = self.pop_ref_type()?;
        if operand.is_some_and(|(_, heap)| types.top_heap(heap) != Some(top)) {
            return Err(self.error(Fault::TypeMismatch));
        }
        Ok(operand)
    }

    fn gc(&mut self, code: u32, immediate: &Immediate) -> Result<(), ValidationError> {
        let context = self.context;
        let at = self.offset;
        let numeric = |field: FieldType| match field.storage {
            StorageType::I8 | StorageType::I16 => true,
            StorageType::Value(ty) => !matches!(ty, Ty::Ref { .. }),
        };
        let any_ref = Ty::Ref {
            heap_type: crate::types::ANY,
            nullable: true,
        };
        match (code, immediate) {
            (0 | 1, Immediate::Index(ty)) => {
                let fields = context.struct_fields(*ty, at)?;
                self.budget.spend(at, fields.len())?;
                if code == 0 {
                    for field in fields.iter().rev() {
                        self.pop(field.storage.unpacked())?;
                    }
                } else if !fields.iter().all(|f| defaultable(f.storage.unpacked())) {
                    return Err(self.error(Fault::TypeMismatch));
                }
                self.push(Some(Self::concrete(*ty, false)))
            }
            (2..=5, Immediate::Indices(ty, field)) => {
                let fields = context.struct_fields(*ty, at)?;
                let Some(&field) = fields.get(*field as usize) else {
                    return Err(self.error(Fault::InvalidIndex(IndexSpace::Field)));
                };
                let packed = !matches!(field.storage, StorageType::Value(_));
                if code == 5 {
                    if !field.mutable {
                        return Err(self.error(Fault::ImmutableGlobal));
                    }
                    return self.pop_types(&[Self::concrete(*ty, true), field.storage.unpacked()]);
                }
                if packed != (code != 2) {
                    return Err(self.error(Fault::TypeMismatch));
                }
                self.effect(&[Self::concrete(*ty, true)], &[field.storage.unpacked()])
            }
            (6 | 7, Immediate::Index(ty)) => {
                let field = context.array_field(*ty, at)?;
                if code == 6 {
                    self.pop_types(&[field.storage.unpacked(), Ty::I32])?;
                } else {
                    if !defaultable(field.storage.unpacked()) {
                        return Err(self.error(Fault::TypeMismatch));
                    }
                    self.pop(Ty::I32)?;
                }
                self.push(Some(Self::concrete(*ty, false)))
            }
            (8, Immediate::Indices(ty, count)) => {
                let field = context.array_field(*ty, at)?;
                if *count as usize > self.budget.limits.operands {
                    return Err(self.error(Fault::LimitExceeded));
                }
                for _ in 0..*count {
                    self.pop(field.storage.unpacked())?;
                }
                self.push(Some(Self::concrete(*ty, false)))
            }
            (9 | 10, Immediate::Indices(ty, segment)) => {
                let field = context.array_field(*ty, at)?;
                self.segment_source(code == 9, field, *segment, numeric(field))?;
                self.effect(&[Ty::I32, Ty::I32], &[Self::concrete(*ty, false)])
            }
            (11..=13, Immediate::Index(ty)) => {
                let field = context.array_field(*ty, at)?;
                let packed = !matches!(field.storage, StorageType::Value(_));
                if packed != (code != 11) {
                    return Err(self.error(Fault::TypeMismatch));
                }
                self.effect(
                    &[Self::concrete(*ty, true), Ty::I32],
                    &[field.storage.unpacked()],
                )
            }
            (14 | 16, Immediate::Index(ty)) => {
                let field = context.array_field(*ty, at)?;
                if !field.mutable {
                    return Err(self.error(Fault::ImmutableGlobal));
                }
                let reference = Self::concrete(*ty, true);
                let value = field.storage.unpacked();
                if code == 14 {
                    self.pop_types(&[reference, Ty::I32, value])
                } else {
                    self.pop_types(&[reference, Ty::I32, value, Ty::I32])
                }
            }
            (15, _) => {
                let array = Ty::Ref {
                    heap_type: crate::types::ARRAY,
                    nullable: true,
                };
                self.effect(&[array], &[Ty::I32])
            }
            (17, Immediate::Indices(dst, src)) => {
                let target = context.array_field(*dst, at)?;
                let source = context.array_field(*src, at)?;
                let compatible = match (target.storage, source.storage) {
                    (StorageType::Value(a), StorageType::Value(b)) => context.canon.matches(b, a),
                    (a, b) => a == b,
                };
                if !target.mutable || !compatible {
                    return Err(self.error(Fault::TypeMismatch));
                }
                self.pop_types(&[
                    Self::concrete(*dst, true),
                    Ty::I32,
                    Self::concrete(*src, true),
                    Ty::I32,
                    Ty::I32,
                ])
            }
            (18 | 19, Immediate::Indices(ty, segment)) => {
                let field = context.array_field(*ty, at)?;
                if !field.mutable {
                    return Err(self.error(Fault::ImmutableGlobal));
                }
                self.segment_source(code == 18, field, *segment, numeric(field))?;
                self.pop_types(&[Self::concrete(*ty, true), Ty::I32, Ty::I32, Ty::I32])
            }
            (
                20..=23,
                Immediate::Cast {
                    nullable,
                    heap_type,
                },
            ) => {
                self.cast_operand(*heap_type)?;
                if code <= 21 {
                    self.push(Some(Ty::I32))
                } else {
                    self.push(Some(Ty::Ref {
                        heap_type: *heap_type,
                        nullable: *nullable,
                    }))
                }
            }
            (24 | 25, Immediate::BranchCast { label, from, to }) => {
                let types = &context.canon;
                let source = Ty::Ref {
                    nullable: from.0,
                    heap_type: from.1,
                };
                let target = Ty::Ref {
                    nullable: to.0,
                    heap_type: to.1,
                };
                declared_type(source, context.types(), at)?;
                declared_type(target, context.types(), at)?;
                if !types.matches(target, source) {
                    return Err(self.error(Fault::TypeMismatch));
                }
                // The operand without the values that pass the cast.
                let difference = Ty::Ref {
                    nullable: from.0 && !to.0,
                    heap_type: from.1,
                };
                let (taken, kept) = if code == 24 {
                    (target, difference)
                } else {
                    (difference, target)
                };
                self.pop(source)?;
                let types_label = self.label(*label)?;
                let Some((&last, rest)) = types_label.split_last() else {
                    return Err(self.error(Fault::TypeMismatch));
                };
                if !types.matches(taken, last) {
                    return Err(self.error(Fault::TypeMismatch));
                }
                self.pop_types(rest)?;
                self.push_types(rest)?;
                self.push(Some(kept))
            }
            (26 | 27, _) => {
                let (from, to) = if code == 26 {
                    (crate::types::EXTERN, crate::types::ANY)
                } else {
                    (crate::types::ANY, crate::types::EXTERN)
                };
                let operand = self.pop_ref_type()?;
                if operand.is_some_and(|(_, heap)| context.canon.top_heap(heap) != Some(from)) {
                    return Err(self.error(Fault::TypeMismatch));
                }
                self.push(Some(Ty::Ref {
                    heap_type: to,
                    nullable: operand.is_none_or(|(nullable, _)| nullable),
                }))
            }
            (28, _) => self.effect(
                &[Ty::I32],
                &[Ty::Ref {
                    heap_type: crate::types::I31,
                    nullable: false,
                }],
            ),
            (29 | 30, _) => self.effect(
                &[Ty::Ref {
                    heap_type: crate::types::I31,
                    nullable: true,
                }],
                &[Ty::I32],
            ),
            _ => {
                let _ = any_ref;
                Err(self.error(Fault::UnsupportedInstruction))
            }
        }
    }

    /// Check the data or element segment that fills an array.
    fn segment_source(
        &mut self,
        data: bool,
        field: FieldType,
        segment: u32,
        numeric: bool,
    ) -> Result<(), ValidationError> {
        if data {
            if !numeric {
                return Err(self.error(Fault::TypeMismatch));
            }
            return self.context.data(segment, self.offset);
        }
        let element = self.context.element(segment, self.offset)?;
        match field.storage {
            StorageType::Value(ty) if self.context.canon.matches(element, ty) => Ok(()),
            _ => Err(self.error(Fault::TypeMismatch)),
        }
    }

    fn bulk(&mut self, op: Opcode, immediate: &Immediate) -> Result<(), ValidationError> {
        let context = self.context;
        let at = self.offset;
        match (op, immediate) {
            (Opcode::Misc(8), Immediate::Indices(data, memory)) => {
                context.data(*data, at)?;
                let address = context.memory(*memory, at)?;
                self.pop_types(&[address, Ty::I32, Ty::I32])
            }
            (Opcode::Misc(9), Immediate::Index(data)) => context.data(*data, at),
            (Opcode::Misc(10), Immediate::Indices(dst, src)) => {
                let dst = context.memory(*dst, at)?;
                let src = context.memory(*src, at)?;
                let size = if dst == src { dst } else { Ty::I32 };
                self.pop_types(&[dst, src, size])
            }
            (Opcode::Misc(11), Immediate::Index(memory)) => {
                let address = context.memory(*memory, at)?;
                self.pop_types(&[address, Ty::I32, address])
            }
            (Opcode::Misc(12), Immediate::Indices(element, table)) => {
                let element = context.element(*element, at)?;
                let table = context.table(*table, at)?;
                if !matches_type(&self.context.canon, Some(element), table.element_type) {
                    return Err(self.error(Fault::TypeMismatch));
                }
                self.pop_types(&[table.limits.address_type.value_type(), Ty::I32, Ty::I32])
            }
            (Opcode::Misc(13), Immediate::Index(element)) => {
                context.element(*element, at).map(|_| ())
            }
            (Opcode::Misc(14), Immediate::Indices(dst, src)) => {
                let dst = context.table(*dst, at)?;
                let src = context.table(*src, at)?;
                if !matches_type(
                    &self.context.canon,
                    Some(src.element_type),
                    dst.element_type,
                ) {
                    return Err(self.error(Fault::TypeMismatch));
                }
                let dst = dst.limits.address_type.value_type();
                let src = src.limits.address_type.value_type();
                let size = if dst == src { dst } else { Ty::I32 };
                self.pop_types(&[dst, src, size])
            }
            (Opcode::Misc(15), Immediate::Index(table)) => {
                let table = context.table(*table, at)?;
                let address = table.limits.address_type.value_type();
                self.effect(&[table.element_type, address], &[address])
            }
            (Opcode::Misc(16), Immediate::Index(table)) => {
                let table = context.table(*table, at)?;
                self.push(Some(table.limits.address_type.value_type()))
            }
            (Opcode::Misc(17), Immediate::Index(table)) => {
                let table = context.table(*table, at)?;
                let address = table.limits.address_type.value_type();
                self.pop_types(&[address, table.element_type, address])
            }
            _ => Err(self.error(Fault::UnsupportedInstruction)),
        }
    }

    fn call(&mut self, signature: &FunctionType, tail: bool) -> Result<(), ValidationError> {
        self.pop_types(&signature.params)?;
        if tail {
            if !matches_values(
                &self.context.canon,
                &signature.results,
                self.returns,
                self.offset,
                self.budget,
            )? {
                return Err(self.error(Fault::InvalidSignature));
            }
            self.make_unreachable();
            Ok(())
        } else {
            self.push_types(&signature.results)
        }
    }

    fn global(&self, index: u32) -> Result<GlobalType, ValidationError> {
        check_index(index, self.visible_globals, IndexSpace::Global, self.offset)?;
        self.context.global(index, self.offset)
    }

    fn block_signature(
        &self,
        signature: &'a BlockType,
    ) -> Result<(&'a [Ty], &'a [Ty]), ValidationError> {
        match signature {
            BlockType::Empty => Ok((&[], &[])),
            BlockType::Result(ty) => {
                declared_type(*ty, self.context.types(), self.offset)?;
                Ok((&[], std::slice::from_ref(ty)))
            }
            BlockType::TypeIndex(index) => {
                let signature = self.context.signature(*index, self.offset)?;
                Ok((&signature.params, &signature.results))
            }
        }
    }

    fn label(&self, depth: u32) -> Result<&'a [Ty], ValidationError> {
        self.frames
            .iter()
            .rev()
            .nth(depth as usize)
            .map(|frame| frame.label())
            .ok_or_else(|| self.error(Fault::InvalidIndex(IndexSpace::Label)))
    }

    fn enter(
        &mut self,
        kind: FrameKind,
        params: &'a [Ty],
        results: &'a [Ty],
    ) -> Result<(), ValidationError> {
        let height = self.values.len();
        append(
            &mut self.frames,
            Frame {
                kind,
                height,
                unreachable: false,
                params,
                results,
                initialized: self.init_log.len(),
            },
            self.offset,
        )?;
        self.push_types(params)
    }

    fn open(
        &mut self,
        kind: FrameKind,
        params: &'a [Ty],
        results: &'a [Ty],
    ) -> Result<(), ValidationError> {
        self.pop_types(params)?;
        self.enter(kind, params, results)
    }

    fn close(&mut self) -> Result<Frame<'a>, ValidationError> {
        let frame = *self.frame();
        self.pop_types(frame.results)?;
        if self.values.len() != frame.height {
            return Err(self.error(Fault::ExtraOperands));
        }
        self.frames.pop();
        // Initialization inside a block does not outlive it.
        for local in self.init_log.drain(frame.initialized..) {
            self.initialized[local as usize] = false;
        }
        Ok(frame)
    }

    fn frame(&self) -> &Frame<'a> {
        self.frames
            .last()
            .expect("a decoded expression always has an open frame")
    }

    fn make_unreachable(&mut self) {
        let frame = self.frames.last_mut().expect("an open control frame");
        self.values.truncate(frame.height);
        frame.unreachable = true;
    }

    fn check_tail(&mut self, types: &[Ty]) -> Result<(), ValidationError> {
        self.budget.spend(self.offset, types.len())?;
        let frame = self.frame();
        let values = &self.values[frame.height..];
        if !frame.unreachable && values.len() < types.len() {
            return Err(self.error(Fault::StackUnderflow));
        }
        if values
            .iter()
            .rev()
            .zip(types.iter().rev())
            .any(|(&a, &b)| !matches_type(&self.context.canon, a, b))
        {
            return Err(self.error(Fault::TypeMismatch));
        }
        Ok(())
    }

    fn pop_any(&mut self) -> Result<Option<Ty>, ValidationError> {
        self.budget.spend(self.offset, 1)?;
        let frame = self.frame();
        if self.values.len() == frame.height {
            if frame.unreachable {
                Ok(None)
            } else {
                Err(self.error(Fault::StackUnderflow))
            }
        } else {
            Ok(self.values.pop().expect("operand above frame height"))
        }
    }

    /// Pop any reference and return its heap type, or None in dead code.
    fn pop_reference(&mut self) -> Result<Option<i64>, ValidationError> {
        match self.pop_any()? {
            None => Ok(None),
            Some(Ty::Ref { heap_type, .. }) => Ok(Some(heap_type)),
            Some(_) => Err(self.error(Fault::TypeMismatch)),
        }
    }

    fn pop(&mut self, ty: Ty) -> Result<(), ValidationError> {
        let actual = self.pop_any()?;
        if matches_type(&self.context.canon, actual, ty) {
            Ok(())
        } else {
            Err(self.error(Fault::TypeMismatch))
        }
    }

    fn pop_types(&mut self, types: &[Ty]) -> Result<(), ValidationError> {
        for &ty in types.iter().rev() {
            self.pop(ty)?;
        }
        Ok(())
    }

    fn push(&mut self, ty: Option<Ty>) -> Result<(), ValidationError> {
        self.budget.spend(self.offset, 1)?;
        if self.values.len() >= self.budget.limits.operands {
            return Err(self.error(Fault::LimitExceeded));
        }
        append(&mut self.values, ty, self.offset)
    }

    fn push_types(&mut self, types: &[Ty]) -> Result<(), ValidationError> {
        for &ty in types {
            self.push(Some(ty))?;
        }
        Ok(())
    }

    fn effect(&mut self, input: &[Ty], output: &[Ty]) -> Result<(), ValidationError> {
        self.pop_types(input)?;
        self.push_types(output)
    }

    fn error(&self, kind: Fault) -> ValidationError {
        error(self.offset, kind)
    }
}
