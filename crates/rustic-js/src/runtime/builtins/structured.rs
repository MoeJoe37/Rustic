//! Structured serialization (HTML §2.7.3, `StructuredSerializeInternal`,
//! `StructuredDeserialize` and the transfer variants) for hosts.
//!
//! A value is serialized into [`Serialized`], a tree that owns its data and
//! holds no heap handles, so it can outlive the source realm or be sent to
//! another agent. Objects are numbered in the order they are recorded;
//! a later occurrence of the same object, a cycle included, is a
//! [`Serialized::Reference`] to that number. Transferred objects are
//! numbered first, in transfer-list order, so references to them resolve
//! to the values the receiver creates from [`Transferred`] records.
//!
//! Platform objects (Blob, DOMException, MessagePort, ...) belong to the
//! host, which serializes, transfers and recreates them through
//! [`CloneHost`].

use std::any::Any;
use std::collections::HashMap;
use std::sync::Arc;

use super::buffer::ElementKind;
use super::typed_array::view_of;
use super::web_host::WebViewKind;
use crate::runtime::agent::{
    Abrupt, Agent, CLONE_DATE, CLONE_EVAL_ERROR, CLONE_MAP, CLONE_SET, JsResult,
};
use crate::runtime::bigint::BigInt;
use crate::runtime::object::{Class, FLAG_EXOTIC, Internal, Object};
use crate::runtime::shape::PropertyKey;
use crate::runtime::string::JsStr;
use crate::runtime::table::{OrderedTable, TABLE_ENTRY_BYTES};
use crate::runtime::value::{Kind, ObjectId, Value};
use crate::runtime::{PropertyDescriptor, StringId};

/// Nesting beyond this depth is a `DataCloneError`, so a deep graph cannot
/// overflow the native stack.
pub const MAX_CLONE_DEPTH: usize = 512;

/// Serialized string-keyed properties in order.
type Properties = Vec<(Arc<[u16]>, Serialized)>;

/// Bytes charged for each serialized node besides its data.
const NODE_BYTES: usize = 32;

/// A serialized value.
#[derive(Clone, Debug)]
pub enum Serialized {
    /// `undefined`.
    Undefined,
    /// `null`.
    Null,
    /// A Boolean.
    Boolean(bool),
    /// A Number.
    Number(f64),
    /// A BigInt.
    BigInt(BigInt),
    /// A String, shared between occurrences of the same string.
    String(Arc<[u16]>),
    /// An object recorded earlier (or transferred), by its number.
    Reference(u32),
    /// An object, numbered in the order objects are recorded.
    Object(Box<SerializedObject>),
}

/// A serialized object.
#[derive(Clone, Debug)]
pub enum SerializedObject {
    /// A Boolean wrapper.
    Boolean(bool),
    /// A Number wrapper.
    Number(f64),
    /// A BigInt wrapper.
    BigInt(BigInt),
    /// A String wrapper.
    String(Arc<[u16]>),
    /// A Date's time value.
    Date(f64),
    /// A RegExp's source and flags.
    RegExp {
        /// `[[OriginalSource]]`.
        source: Arc<[u16]>,
        /// `[[OriginalFlags]]`.
        flags: Arc<[u16]>,
    },
    /// An ArrayBuffer's bytes; `max` is set for a resizable buffer.
    ArrayBuffer {
        /// The contents.
        bytes: Vec<u8>,
        /// `[[ArrayBufferMaxByteLength]]`.
        max: Option<usize>,
    },
    /// A typed array or DataView over the buffer serialized in `buffer`
    /// (an ArrayBuffer or a reference to one).
    View {
        /// The constructor.
        kind: WebViewKind,
        /// The viewed buffer.
        buffer: Serialized,
        /// `[[ByteOffset]]`.
        offset: usize,
        /// The length in elements (bytes for a DataView); `None` tracks
        /// the buffer's length.
        length: Option<usize>,
    },
    /// A Map's entries.
    Map(Vec<(Serialized, Serialized)>),
    /// A Set's values.
    Set(Vec<Serialized>),
    /// An Error.
    Error {
        /// The constructor, one of the native error names.
        name: ErrorName,
        /// The own `message`, when it is a data property.
        message: Option<Arc<[u16]>>,
        /// The own `cause`, when it is a data property.
        cause: Option<Serialized>,
    },
    /// An Array: its length and enumerable own properties.
    Array {
        /// The `length`.
        length: u32,
        /// Enumerable own string-keyed properties.
        properties: Vec<(Arc<[u16]>, Serialized)>,
    },
    /// An ordinary object's enumerable own string-keyed properties.
    Object(Vec<(Arc<[u16]>, Serialized)>),
    /// A serializable platform object.
    Host(HostRecord),
}

/// The native error constructors an Error is recreated with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorName {
    /// `Error`, and any other name.
    Error,
    /// `EvalError`.
    EvalError,
    /// `RangeError`.
    RangeError,
    /// `ReferenceError`.
    ReferenceError,
    /// `SyntaxError`.
    SyntaxError,
    /// `TypeError`.
    TypeError,
    /// `URIError`.
    UriError,
}

impl ErrorName {
    const ALL: [(Self, &'static str); 7] = [
        (Self::Error, "Error"),
        (Self::EvalError, "EvalError"),
        (Self::RangeError, "RangeError"),
        (Self::ReferenceError, "ReferenceError"),
        (Self::SyntaxError, "SyntaxError"),
        (Self::TypeError, "TypeError"),
        (Self::UriError, "URIError"),
    ];
}

/// A platform object's serialized or transferred data, opaque to the
/// engine.
#[derive(Clone)]
pub struct HostRecord {
    /// The interface name, such as `Blob`.
    pub interface: &'static str,
    /// The host's data.
    pub data: Arc<dyn Any + Send + Sync>,
}

impl std::fmt::Debug for HostRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostRecord")
            .field("interface", &self.interface)
            .finish_non_exhaustive()
    }
}

/// The data holder of one transferred object.
#[derive(Debug)]
pub enum Transferred {
    /// A detached ArrayBuffer's bytes; `max` is set for a resizable one.
    ArrayBuffer {
        /// The contents.
        bytes: Vec<u8>,
        /// `[[ArrayBufferMaxByteLength]]`.
        max: Option<usize>,
    },
    /// A transferred platform object.
    Host(HostRecord),
}

/// The result of `StructuredSerializeWithTransfer`.
#[derive(Debug)]
pub struct SerializedWithTransfer {
    /// The serialized value.
    pub value: Serialized,
    /// The transfer data holders, in transfer-list order.
    pub transferred: Vec<Transferred>,
}

/// Why serialization or deserialization stopped.
#[derive(Debug)]
pub enum CloneError {
    /// A script exception or other abrupt completion, propagated as is.
    Abrupt(Abrupt),
    /// The value cannot be cloned: the host throws a `DataCloneError`
    /// DOMException with this message.
    DataClone(String),
}

impl From<Abrupt> for CloneError {
    fn from(abrupt: Abrupt) -> Self {
        Self::Abrupt(abrupt)
    }
}

impl From<crate::runtime::OutOfMemory> for CloneError {
    fn from(_: crate::runtime::OutOfMemory) -> Self {
        Self::Abrupt(Abrupt::OutOfMemory)
    }
}

fn data_clone<T>(message: &str) -> Result<T, CloneError> {
    Err(CloneError::DataClone(message.to_owned()))
}

/// The host's part of structured cloning: platform objects.
pub trait CloneHost {
    /// The serialization steps of a serializable platform object, or
    /// `None` when `object` is not one (a `DataCloneError`).
    fn serialize(
        &mut self,
        agent: &mut Agent,
        object: ObjectId,
        for_storage: bool,
    ) -> Result<Option<HostRecord>, CloneError> {
        let _ = (agent, object, for_storage);
        Ok(None)
    }

    /// The deserialization steps: a new platform object in the current
    /// realm.
    fn deserialize(&mut self, agent: &mut Agent, record: &HostRecord) -> Result<Value, CloneError> {
        let _ = agent;
        data_clone(&format!("{} cannot be deserialized here", record.interface))
    }

    /// Whether an object the engine sees as ordinary is a platform object
    /// (one whose state the host keeps elsewhere), which cannot be
    /// cloned unless [`Self::serialize`] handles it.
    fn is_platform_object(&mut self, agent: &mut Agent, object: ObjectId) -> bool {
        let _ = (agent, object);
        false
    }

    /// Whether `object` is a transferable platform object, and if so
    /// whether it is already detached.
    fn transferable(&mut self, agent: &Agent, object: ObjectId) -> Option<bool> {
        let _ = (agent, object);
        None
    }

    /// The transfer steps: take the object's data and detach it.
    fn transfer(&mut self, agent: &mut Agent, object: ObjectId) -> Result<HostRecord, CloneError> {
        let _ = (agent, object);
        data_clone("the object cannot be transferred")
    }

    /// The transfer-receiving steps: a new platform object in the current
    /// realm.
    fn receive(&mut self, agent: &mut Agent, record: HostRecord) -> Result<Value, CloneError> {
        let _ = agent;
        data_clone(&format!("{} cannot be received here", record.interface))
    }
}

/// A host with no platform objects.
impl CloneHost for () {}

enum Transfer {
    Buffer(ObjectId),
    Host(ObjectId),
}

impl Agent {
    /// `StructuredSerialize(value)`, or `StructuredSerializeForStorage`.
    pub fn structured_serialize(
        &mut self,
        value: Value,
        for_storage: bool,
        host: &mut dyn CloneHost,
    ) -> Result<Serialized, CloneError> {
        let mut serializer = Serializer::new(self, host, for_storage);
        serializer.value(value, 0)
    }

    /// `StructuredSerializeWithTransfer(value, transferList)`. The objects
    /// are detached only once serialization has succeeded.
    pub fn structured_serialize_with_transfer(
        &mut self,
        value: Value,
        transfer_list: &[Value],
        host: &mut dyn CloneHost,
    ) -> Result<SerializedWithTransfer, CloneError> {
        let mut transfers = Vec::with_capacity(transfer_list.len());
        let mut serializer = Serializer::new(self, host, false);
        for &item in transfer_list {
            let Some(object) = item.as_object() else {
                return data_clone("the transfer list holds a value that is not transferable");
            };
            if let Some(data) = serializer.agent.buffer_data(object) {
                if data.shared {
                    return data_clone("a SharedArrayBuffer cannot be transferred");
                }
                transfers.push(Transfer::Buffer(object));
            } else if serializer
                .host
                .transferable(serializer.agent, object)
                .is_some()
            {
                transfers.push(Transfer::Host(object));
            } else {
                return data_clone("the transfer list holds an object that is not transferable");
            }
            if serializer.memory.contains_key(&object) {
                return data_clone("the transfer list holds the same object twice");
            }
            serializer.record(object);
        }
        let value = serializer.value(value, 0)?;
        let Serializer { agent, host, .. } = serializer;
        for transfer in &transfers {
            match *transfer {
                Transfer::Buffer(buffer) => {
                    if agent.is_detached_buffer(buffer) {
                        return data_clone("a transferred ArrayBuffer is already detached");
                    }
                    if !agent.can_transfer_array_buffer(buffer) {
                        return data_clone("the ArrayBuffer cannot be transferred");
                    }
                }
                Transfer::Host(object) => {
                    if host.transferable(agent, object) != Some(false) {
                        return data_clone("a transferred object is already detached");
                    }
                }
            }
        }
        let mut transferred = Vec::with_capacity(transfers.len());
        for transfer in transfers {
            transferred.push(match transfer {
                Transfer::Buffer(buffer) => {
                    let max = agent
                        .buffer_data(buffer)
                        .filter(|data| data.is_resizable())
                        .and_then(|data| data.max);
                    let bytes = agent
                        .buffer_data_mut_for_host(buffer)
                        .and_then(|data| data.bytes.take())
                        .unwrap_or_default();
                    Transferred::ArrayBuffer { bytes, max }
                }
                Transfer::Host(object) => Transferred::Host(host.transfer(agent, object)?),
            });
        }
        Ok(SerializedWithTransfer { value, transferred })
    }

    /// `StructuredDeserialize(serialized, current realm)`.
    pub fn structured_deserialize(
        &mut self,
        serialized: &Serialized,
        host: &mut dyn CloneHost,
    ) -> Result<Value, CloneError> {
        let mut deserializer = Deserializer {
            agent: self,
            host,
            memory: Vec::new(),
        };
        deserializer.value(serialized)
    }

    /// `StructuredDeserializeWithTransfer`: the value and the objects made
    /// from the transfer data holders, in order.
    pub fn structured_deserialize_with_transfer(
        &mut self,
        serialized: &Serialized,
        transferred: Vec<Transferred>,
        host: &mut dyn CloneHost,
    ) -> Result<(Value, Vec<Value>), CloneError> {
        let count = transferred.len();
        let mut deserializer = Deserializer {
            agent: self,
            host,
            memory: Vec::with_capacity(count),
        };
        for holder in transferred {
            let value = match holder {
                Transferred::ArrayBuffer { bytes, max } => {
                    Value::object(deserializer.agent.buffer_from_vec(bytes, max)?)
                }
                Transferred::Host(record) => {
                    deserializer.host.receive(deserializer.agent, record)?
                }
            };
            deserializer.memory.push(value);
        }
        let value = deserializer.value(serialized)?;
        Ok((value, deserializer.memory[..count].to_vec()))
    }

    /// A new ArrayBuffer in the current realm that takes `bytes`;
    /// resizable up to `max` when given.
    fn buffer_from_vec(&mut self, bytes: Vec<u8>, max: Option<usize>) -> JsResult<ObjectId> {
        if max.is_some_and(|max| max < bytes.len()) {
            return self.type_error("the buffer is longer than its maximum length");
        }
        let prototype = self.intrinsics.array_buffer_prototype;
        let buffer = self.allocate_array_buffer(prototype, 0, max)?;
        self.heap.charge(bytes.len())?;
        if let Some(data) = self.buffer_data_mut_for_host(buffer) {
            data.bytes = Some(bytes);
        }
        Ok(buffer)
    }
}

struct Serializer<'a> {
    agent: &'a mut Agent,
    host: &'a mut dyn CloneHost,
    for_storage: bool,
    memory: HashMap<ObjectId, u32>,
    strings: HashMap<StringId, Arc<[u16]>>,
    /// Bytes the serialized form holds so far, bounded by the heap limit.
    bytes: usize,
}

impl<'a> Serializer<'a> {
    fn new(agent: &'a mut Agent, host: &'a mut dyn CloneHost, for_storage: bool) -> Self {
        Self {
            agent,
            host,
            for_storage,
            memory: HashMap::new(),
            strings: HashMap::new(),
            bytes: 0,
        }
    }

    fn charge(&mut self, bytes: usize) -> Result<(), CloneError> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > self.agent.heap.byte_limit() {
            return Err(CloneError::Abrupt(Abrupt::OutOfMemory));
        }
        Ok(())
    }

    fn record(&mut self, object: ObjectId) {
        let number = u32::try_from(self.memory.len()).expect("the heap bounds the object count");
        self.memory.insert(object, number);
    }

    fn string(&mut self, id: StringId) -> Result<Arc<[u16]>, CloneError> {
        if let Some(units) = self.strings.get(&id) {
            return Ok(units.clone());
        }
        let units: Arc<[u16]> = self.agent.heap.string(id).to_units().into();
        self.charge(units.len() * 2)?;
        self.strings.insert(id, units.clone());
        Ok(units)
    }

    fn string_value(&mut self, value: Value) -> Result<Arc<[u16]>, CloneError> {
        match value.as_string() {
            Some(id) => self.string(id),
            None => Ok(Arc::from([])),
        }
    }

    fn value(&mut self, value: Value, depth: usize) -> Result<Serialized, CloneError> {
        self.charge(NODE_BYTES)?;
        Ok(match value.kind() {
            Kind::Undefined | Kind::Uninitialized => Serialized::Undefined,
            Kind::Null => Serialized::Null,
            Kind::Boolean(b) => Serialized::Boolean(b),
            Kind::Number(n) => Serialized::Number(n),
            Kind::String(id) => Serialized::String(self.string(id)?),
            Kind::BigInt(id) => {
                let b = self.agent.heap.bigint(id).clone();
                self.charge(b.storage_bytes())?;
                Serialized::BigInt(b)
            }
            Kind::Symbol(_) => return data_clone("a Symbol cannot be cloned"),
            Kind::Object(object) => {
                if let Some(&number) = self.memory.get(&object) {
                    return Ok(Serialized::Reference(number));
                }
                if depth >= MAX_CLONE_DEPTH {
                    return data_clone("the value is nested too deeply to clone");
                }
                Serialized::Object(Box::new(self.object(object, depth + 1)?))
            }
        })
    }

    fn object(&mut self, object: ObjectId, depth: usize) -> Result<SerializedObject, CloneError> {
        let class = self.agent.class(object);
        let slots = Slots::of(self.agent, object, class);
        if class == Class::Host || slots.platform {
            let for_storage = self.for_storage;
            let Some(record) = self.host.serialize(self.agent, object, for_storage)? else {
                return data_clone("the platform object cannot be cloned");
            };
            self.record(object);
            return Ok(SerializedObject::Host(record));
        }
        let primitive = self.agent.primitive_of(object);
        let simple = match (class, primitive.map(Value::kind)) {
            (Class::Boolean, Some(Kind::Boolean(b))) => Some(SerializedObject::Boolean(b)),
            (Class::Number, Some(Kind::Number(n))) => Some(SerializedObject::Number(n)),
            (Class::Date, Some(Kind::Number(n))) => Some(SerializedObject::Date(n)),
            (Class::String, Some(Kind::String(id))) => {
                Some(SerializedObject::String(self.string(id)?))
            }
            (Class::BigInt, Some(Kind::BigInt(id))) => {
                Some(SerializedObject::BigInt(self.agent.heap.bigint(id).clone()))
            }
            (Class::Symbol, _) => return data_clone("a Symbol object cannot be cloned"),
            _ => None,
        };
        if let Some(simple) = simple {
            self.record(object);
            return Ok(simple);
        }
        if let Some((source, flags)) = slots.regexp {
            let source = self.string_value(source)?;
            let flags = self.string_value(flags)?;
            self.record(object);
            return Ok(SerializedObject::RegExp { source, flags });
        }
        if let Some(data) = self.agent.buffer_data(object) {
            if data.shared {
                return data_clone("a SharedArrayBuffer cannot be cloned here");
            }
            let max = data.max.filter(|_| data.is_resizable());
            let Some(bytes) = self.agent.array_buffer_bytes(object).map(|b| b.to_vec()) else {
                return data_clone("a detached ArrayBuffer cannot be cloned");
            };
            self.charge(bytes.len())?;
            self.record(object);
            return Ok(SerializedObject::ArrayBuffer { bytes, max });
        }
        let view = match view_of(self.agent, object) {
            Some(view) => Some((
                WebViewKind::Typed(u8::try_from(view.kind.index()).expect("twelve kinds")),
                view.buffer,
                view.offset,
                view.length,
            )),
            None => slots
                .data_view
                .map(|(buffer, offset, length)| (WebViewKind::DataView, buffer, offset, length)),
        };
        if let Some((kind, buffer, offset, length)) = view {
            let buffer = self.value(Value::object(buffer), depth)?;
            self.record(object);
            return Ok(SerializedObject::View {
                kind,
                buffer,
                offset,
                length,
            });
        }
        if let Some(entries) = slots.entries {
            self.record(object);
            return Ok(if class == Class::Map {
                let mut out = Vec::with_capacity(entries.len());
                for (key, value) in entries {
                    let key = self.value(key, depth)?;
                    out.push((key, self.value(value, depth)?));
                }
                SerializedObject::Map(out)
            } else {
                let mut out = Vec::with_capacity(entries.len());
                for (key, _) in entries {
                    out.push(self.value(key, depth)?);
                }
                SerializedObject::Set(out)
            });
        }
        if class == Class::Error && !slots.any {
            let key = PropertyKey::String(self.agent.names.name);
            let name = self.agent.get(object, key)?;
            let name = name
                .as_string()
                .and_then(|id| {
                    let text = self.agent.heap.string(id).to_text();
                    ErrorName::ALL
                        .iter()
                        .find(|(_, n)| *n == text)
                        .map(|(e, _)| *e)
                })
                .unwrap_or(ErrorName::Error);
            let key = PropertyKey::String(self.agent.names.message);
            let message = match self.agent.get_own_property(object, key)? {
                Some(PropertyDescriptor {
                    value: Some(value), ..
                }) => {
                    let text = self.agent.to_string(value)?;
                    Some(self.string(text)?)
                }
                _ => None,
            };
            let key = self.agent.heap.key("cause")?;
            let cause = match self.agent.get_own_property(object, key)? {
                Some(PropertyDescriptor {
                    value: Some(value), ..
                }) => Some(value),
                _ => None,
            };
            self.record(object);
            let cause = match cause {
                Some(value) => Some(self.value(value, depth)?),
                None => None,
            };
            return Ok(SerializedObject::Error {
                name,
                message,
                cause,
            });
        }
        if class == Class::Array && !slots.any {
            let key = PropertyKey::String(self.agent.names.length);
            let length = self
                .agent
                .get_own_property(object, key)?
                .and_then(|d| d.value)
                .and_then(Value::as_number)
                .unwrap_or(0.0);
            self.record(object);
            let properties = self.properties(object, depth)?;
            return Ok(SerializedObject::Array {
                // An array length is a uint32.
                length: length as u32,
                properties,
            });
        }
        if self.agent.is_callable(Value::object(object)) {
            return data_clone("a function cannot be cloned");
        }
        let ordinary = match class {
            Class::Ordinary => {
                !slots.any
                    && !self.agent.is_exotic(object)
                    && !self.host.is_platform_object(self.agent, object)
            }
            Class::Arguments => !slots.any || slots.arguments,
            _ => false,
        };
        if !ordinary {
            return data_clone("the object cannot be cloned");
        }
        self.record(object);
        Ok(SerializedObject::Object(self.properties(object, depth)?))
    }

    /// `EnumerableOwnProperties(value, key)`, then each property still
    /// present when its turn comes.
    fn properties(&mut self, object: ObjectId, depth: usize) -> Result<Properties, CloneError> {
        let keys = self.agent.own_property_keys(object)?;
        let mut enumerable = Vec::new();
        for key in keys {
            if matches!(key, PropertyKey::Symbol(_)) {
                continue;
            }
            if self
                .agent
                .get_own_property(object, key)?
                .is_some_and(|d| d.enumerable == Some(true))
            {
                enumerable.push(key);
            }
        }
        let mut out = Vec::with_capacity(enumerable.len());
        for key in enumerable {
            if self.agent.get_own_property(object, key)?.is_none() {
                continue;
            }
            let value = self.agent.get(object, key)?;
            let name: Arc<[u16]> = match key {
                PropertyKey::Index(index) => {
                    let units: Vec<u16> = index.to_string().encode_utf16().collect();
                    self.charge(units.len() * 2)?;
                    units.into()
                }
                PropertyKey::String(id) => self.string(id)?,
                PropertyKey::Symbol(_) => unreachable!("symbols are skipped"),
            };
            out.push((name, self.value(value, depth)?));
        }
        Ok(out)
    }
}

/// What serialization needs from an object's internal slots, read once.
struct Slots {
    /// Any internal slot at all.
    any: bool,
    /// A platform object's slots.
    platform: bool,
    /// A mapped arguments object's parameter map.
    arguments: bool,
    regexp: Option<(Value, Value)>,
    data_view: Option<(ObjectId, usize, Option<usize>)>,
    /// A Map's or Set's entries.
    entries: Option<Vec<(Value, Value)>>,
}

impl Slots {
    fn of(agent: &Agent, object: ObjectId, class: Class) -> Self {
        let internal = agent.heap.object(object).internal();
        Self {
            any: internal.is_some(),
            platform: matches!(
                internal,
                Some(
                    Internal::Host(_)
                        | Internal::HostState { .. }
                        | Internal::HostError { .. }
                        | Internal::HostIndexed(_)
                        | Internal::HostNamed(_)
                        | Internal::WindowProxy(_)
                )
            ),
            arguments: matches!(internal, Some(Internal::Arguments { .. })),
            regexp: match internal {
                Some(Internal::RegExp { source, flags, .. }) => Some((*source, *flags)),
                _ => None,
            },
            data_view: match internal {
                Some(Internal::DataView {
                    buffer,
                    offset,
                    length,
                }) => Some((*buffer, *offset, *length)),
                _ => None,
            },
            entries: match internal {
                Some(Internal::Table(table)) if matches!(class, Class::Map | Class::Set) => {
                    Some((0..table.extent()).filter_map(|i| table.at(i)).collect())
                }
                _ => None,
            },
        }
    }
}

struct Deserializer<'a> {
    agent: &'a mut Agent,
    host: &'a mut dyn CloneHost,
    /// Values by object number; transferred objects come first.
    memory: Vec<Value>,
}

impl Deserializer<'_> {
    fn string(&mut self, units: &[u16]) -> JsResult<Value> {
        self.agent.string_from(JsStr::from_units(units))
    }

    fn value(&mut self, serialized: &Serialized) -> Result<Value, CloneError> {
        Ok(match serialized {
            Serialized::Undefined => Value::UNDEFINED,
            Serialized::Null => Value::NULL,
            Serialized::Boolean(b) => Value::boolean(*b),
            Serialized::Number(n) => Value::number(*n),
            Serialized::BigInt(b) => self.agent.bigint_value(b.clone())?,
            Serialized::String(units) => self.string(units)?,
            Serialized::Reference(number) => match self.memory.get(*number as usize) {
                Some(&value) => value,
                None => return data_clone("the serialized value is malformed"),
            },
            Serialized::Object(object) => self.object(object)?,
        })
    }

    fn wrapper(&mut self, class: Class, prototype: ObjectId, primitive: Value) -> JsResult<Value> {
        let mut object = Object::new(class, Some(prototype));
        object.extra_mut().primitive = Some(primitive);
        self.agent
            .heap
            .charge(std::mem::size_of::<crate::runtime::object::Extra>())?;
        let o = self.agent.heap.alloc_object(object)?;
        if class == Class::String {
            let length = self
                .agent
                .heap
                .string(primitive.as_string().expect("a string primitive"))
                .len();
            let key = PropertyKey::String(self.agent.names.length);
            self.agent.define_property_or_throw(
                o,
                key,
                PropertyDescriptor::data_with(Value::number(length as f64), false, false, false),
            )?;
        }
        Ok(Value::object(o))
    }

    fn object(&mut self, serialized: &SerializedObject) -> Result<Value, CloneError> {
        let intrinsics = self.agent.intrinsics;
        let value = match serialized {
            SerializedObject::Boolean(b) => self.wrapper(
                Class::Boolean,
                intrinsics.boolean_prototype,
                Value::boolean(*b),
            )?,
            SerializedObject::Number(n) => self.wrapper(
                Class::Number,
                intrinsics.number_prototype,
                Value::number(*n),
            )?,
            SerializedObject::BigInt(b) => {
                let primitive = self.agent.bigint_value(b.clone())?;
                self.wrapper(Class::BigInt, intrinsics.bigint_prototype, primitive)?
            }
            SerializedObject::String(units) => {
                let primitive = self.string(units)?;
                self.wrapper(Class::String, intrinsics.string_prototype, primitive)?
            }
            SerializedObject::Date(time) => self.wrapper(
                Class::Date,
                intrinsics.clone_prototypes[CLONE_DATE],
                Value::number(*time),
            )?,
            SerializedObject::RegExp { source, flags } => {
                let source = self.string(source)?;
                let flags = self.string(flags)?;
                super::regexp::regexp_create(self.agent, source, flags)?
            }
            SerializedObject::ArrayBuffer { bytes, max } => {
                Value::object(self.agent.buffer_from_vec(bytes.clone(), *max)?)
            }
            SerializedObject::View {
                kind,
                buffer,
                offset,
                length,
            } => {
                let buffer = self.value(buffer)?;
                let Some(buffer) = buffer
                    .as_object()
                    .filter(|&b| self.agent.buffer_data(b).is_some())
                else {
                    return data_clone("the serialized view has no buffer");
                };
                Value::object(self.view(*kind, buffer, *offset, *length)?)
            }
            SerializedObject::Map(entries) => {
                let map = self.table_object(Class::Map, intrinsics.clone_prototypes[CLONE_MAP])?;
                let mut pairs = Vec::with_capacity(entries.len());
                for (key, value) in entries {
                    let key = self.value(key)?;
                    pairs.push((key, self.value(value)?));
                }
                self.fill_table(map, pairs)?;
                return Ok(Value::object(map));
            }
            SerializedObject::Set(values) => {
                let set = self.table_object(Class::Set, intrinsics.clone_prototypes[CLONE_SET])?;
                let mut pairs = Vec::with_capacity(values.len());
                for value in values {
                    let value = self.value(value)?;
                    pairs.push((value, value));
                }
                self.fill_table(set, pairs)?;
                return Ok(Value::object(set));
            }
            SerializedObject::Error {
                name,
                message,
                cause,
            } => {
                let prototype = match name {
                    ErrorName::Error => intrinsics.error_prototype,
                    ErrorName::EvalError => intrinsics.clone_prototypes[CLONE_EVAL_ERROR],
                    ErrorName::RangeError => intrinsics.range_error_prototype,
                    ErrorName::ReferenceError => intrinsics.reference_error_prototype,
                    ErrorName::SyntaxError => intrinsics.syntax_error_prototype,
                    ErrorName::TypeError => intrinsics.type_error_prototype,
                    ErrorName::UriError => intrinsics.uri_error_prototype,
                };
                let error = self.agent.new_error_object_with(prototype)?;
                if let Some(message) = message {
                    let message = self.string(message)?;
                    let key = PropertyKey::String(self.agent.names.message);
                    self.agent.define_property_or_throw(
                        error,
                        key,
                        PropertyDescriptor::data_with(message, true, false, true),
                    )?;
                }
                self.memory.push(Value::object(error));
                if let Some(cause) = cause {
                    let cause = self.value(cause)?;
                    let key = self.agent.heap.key("cause")?;
                    self.agent.define_property_or_throw(
                        error,
                        key,
                        PropertyDescriptor::data_with(cause, true, false, true),
                    )?;
                }
                return Ok(Value::object(error));
            }
            SerializedObject::Array { length, properties } => {
                let array = self.agent.new_array()?;
                let key = PropertyKey::String(self.agent.names.length);
                self.agent
                    .set(array, key, Value::number(f64::from(*length)), true)?;
                self.memory.push(Value::object(array));
                self.properties(array, properties)?;
                return Ok(Value::object(array));
            }
            SerializedObject::Object(properties) => {
                let object = self.agent.new_object()?;
                self.memory.push(Value::object(object));
                self.properties(object, properties)?;
                return Ok(Value::object(object));
            }
            SerializedObject::Host(record) => self.host.deserialize(self.agent, record)?,
        };
        self.memory.push(value);
        Ok(value)
    }

    fn properties(
        &mut self,
        object: ObjectId,
        properties: &[(Arc<[u16]>, Serialized)],
    ) -> Result<(), CloneError> {
        for (name, value) in properties {
            let value = self.value(value)?;
            let key = self.agent.heap.key_for(&JsStr::from_units(name))?;
            self.agent.create_data_property(object, key, value)?;
        }
        Ok(())
    }

    fn table_object(&mut self, class: Class, prototype: ObjectId) -> JsResult<ObjectId> {
        let mut object = Object::new(class, Some(prototype));
        object.extra_mut().internal = Some(Internal::Table(Box::default()));
        self.agent
            .heap
            .charge(std::mem::size_of::<crate::runtime::object::Extra>())?;
        let o = self.agent.heap.alloc_object(object)?;
        self.memory.push(Value::object(o));
        Ok(o)
    }

    fn fill_table(&mut self, object: ObjectId, pairs: Vec<(Value, Value)>) -> JsResult<()> {
        let mut table = OrderedTable::default();
        let mut added = 0;
        for (key, value) in pairs {
            if table.set(self.agent, key, value) {
                added += 1;
            }
        }
        self.agent.heap.charge(added * TABLE_ENTRY_BYTES)?;
        self.agent.heap.object_mut(object).extra_mut().internal =
            Some(Internal::Table(Box::new(table)));
        Ok(())
    }

    fn view(
        &mut self,
        kind: WebViewKind,
        buffer: ObjectId,
        offset: usize,
        length: Option<usize>,
    ) -> Result<ObjectId, CloneError> {
        let (element_size, typed) = match kind {
            WebViewKind::DataView => (1, None),
            WebViewKind::Typed(index) => match ElementKind::ALL.get(usize::from(index)) {
                Some(&kind) => (kind.size(), Some(kind)),
                None => return data_clone("the serialized view has an unknown type"),
            },
        };
        let total = self.agent.buffer_len(buffer).unwrap_or(0);
        let fits = match length {
            Some(length) => length
                .checked_mul(element_size)
                .and_then(|bytes| bytes.checked_add(offset))
                .is_some_and(|end| end <= total),
            None => offset <= total,
        };
        if !fits || offset % element_size != 0 {
            return data_clone("the serialized view is outside its buffer");
        }
        self.agent
            .heap
            .charge(std::mem::size_of::<crate::runtime::object::Extra>())?;
        let object = match typed {
            None => {
                let mut object = Object::new(
                    Class::DataView,
                    Some(self.agent.intrinsics.data_view_prototype),
                );
                object.extra_mut().internal = Some(Internal::DataView {
                    buffer,
                    offset,
                    length,
                });
                object
            }
            Some(kind) => {
                let prototype = self.agent.intrinsics.typed_array_prototypes[kind.index()];
                let mut object = Object::new(Class::TypedArray, Some(prototype));
                object.set_flag(FLAG_EXOTIC, true);
                object.extra_mut().internal = Some(Internal::TypedArray {
                    buffer,
                    kind,
                    offset,
                    length,
                });
                object
            }
        };
        Ok(self.agent.heap.alloc_object(object)?)
    }
}
