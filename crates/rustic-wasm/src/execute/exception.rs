//! Exception tag identities and exceptions that cross the host boundary.

use std::rc::Rc;

use super::{ExternalReference, HostValue};
use crate::ValueType;

/// An exception tag with its own identity. A module-defined tag gets a new
/// identity per instance; an imported tag keeps the identity it was given.
/// Two tags match only when they are the same identity.
#[derive(Clone, Debug)]
pub struct ExceptionTag(Rc<[ValueType]>);

impl ExceptionTag {
    /// Allocate a fresh tag whose payload has these parameter types.
    pub fn new(params: &[ValueType]) -> Self {
        Self(Rc::from(params))
    }

    /// The payload's value types.
    pub fn params(&self) -> &[ValueType] {
        &self.0
    }

    /// Whether both handles name the same tag.
    pub fn same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    /// Heap bytes retained by a tag with `params` parameters.
    pub const fn storage_bytes(params: usize) -> usize {
        2 * size_of::<usize>() + params * size_of::<ValueType>()
    }
}

/// An exception that leaves an invocation uncaught, or that a host raises
/// into the instance that called it.
///
/// `origin` is the host's identity for the exception (for example its
/// `WebAssembly.Exception` object). The interpreter keeps it while the
/// exception is in flight and hands it back unchanged, so rethrowing an
/// exception preserves its identity. Embedders trace references in
/// `values` and `origin` while they hold one.
#[derive(Clone, Debug)]
pub struct ThrownException {
    /// The exception's tag.
    pub tag: ExceptionTag,
    /// The payload, matching the tag's parameter types.
    pub values: Vec<HostValue>,
    /// The host identity of the exception, when the host created it.
    pub origin: Option<ExternalReference>,
}

impl ThrownException {
    /// Whether the payload matches the tag's parameter types.
    pub fn is_well_typed(&self) -> bool {
        self.values.len() == self.tag.params().len()
            && self
                .values
                .iter()
                .zip(self.tag.params())
                .all(|(value, &ty)| value.value_type() == ty)
    }
}
