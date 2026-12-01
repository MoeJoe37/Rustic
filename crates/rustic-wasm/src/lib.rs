//! Rustic's bounded WebAssembly decoder, validator, and interpreter.
//!
//! Follow the module boundary from [`decode_module`] through
//! [`validate_module`] to [`Instance::instantiate`]. The scanner also exposes
//! borrowed section and instruction spans for diagnostic tools.

#![warn(missing_docs)]

mod binary;
mod execute;
mod instructions;
mod module;
mod reader;
mod sections;
mod types;
mod validate;

pub use binary::{
    BinaryLimits, BinaryModule, FunctionBody, LocalGroup, Section, SectionKind, ValueType,
    scan_module,
};
pub use execute::{
    AnyReference, ExceptionTag, ExecutionError, ExecutionErrorKind, ExecutionLimits, ExecutionTier,
    ExternalReference, FunctionAddress, FunctionImport, GcObject, GcStats, HostCall, HostDispatch,
    HostTrap, HostValue, Instance, InstanceImports, InstanceLimits, LinearMemory,
    MEMORY_PAGE_BYTES, MEMORY32_MAX_PAGES, NumericGlobal, NumericInstance, PreparedInstance,
    Reference, ReferenceRoot, ReferenceTable, SharedGlobal, TableEntry, ThrownException,
    TracingHostDispatch, Value,
};
pub use instructions::{
    BlockType, Catch, Immediate, Instruction, InstructionLimits, Opcode, decode_instructions,
};
pub use module::{
    ActiveSegment, AddressType, CompositeType, DataSegment, Declaration, Declarations,
    DecodedModule, ElementItems, ElementMode, ElementSegment, Export, ExportIndex, FieldType,
    Function, FunctionType, Global, GlobalType, Import, ImportType, Limits, StorageType, SubType,
    Table, TableType,
};
pub use reader::{BinaryError, BinaryErrorKind};
pub use sections::{DecodeLimits, StreamingDecoder, decode_module};
pub use types::CanonicalTypeId;
pub use validate::{
    IndexSpace, ValidatedModule, ValidationError, ValidationErrorKind, ValidationLimits,
    validate_module,
};
