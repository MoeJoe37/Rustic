//! `structuredClone()` (HTML §2.7.10) and the page's platform-object
//! hooks for structured serialization: Blob and DOMException are
//! serializable; MessagePort is transferable.
//!
//! The engine serializes into self-contained records
//! ([`rustic_js::runtime::Serialized`]); a failure that is not a script
//! exception becomes a `DataCloneError` DOMException.

use rustic_js::runtime::{
    Abrupt, Agent, CloneError, CloneHost, HostRecord, JsResult, ObjectId, Serialized,
    SerializedWithTransfer, Transferred, Value,
};

use super::blob;
use super::events::define_method;

/// The page's platform objects, for the engine's structured clone.
pub(super) struct PageCloneHost;

struct BlobRecord {
    bytes: Vec<u8>,
    media_type: String,
    file: Option<blob::FileInfo>,
}

struct ExceptionRecord {
    name: Vec<u16>,
    message: Vec<u16>,
}

const DOM_EXCEPTION: &str = "DOMException";

impl CloneHost for PageCloneHost {
    fn serialize(
        &mut self,
        agent: &mut Agent,
        object: ObjectId,
        _for_storage: bool,
    ) -> Result<Option<HostRecord>, CloneError> {
        if let Some(data) = blob::find(agent, Value::object(object)) {
            let record = BlobRecord {
                bytes: data.bytes.clone(),
                media_type: data.media_type.clone(),
                file: data.file.clone(),
            };
            return Ok(Some(HostRecord {
                interface: if record.file.is_some() {
                    "File"
                } else {
                    "Blob"
                },
                data: std::sync::Arc::new(record),
            }));
        }
        if let Some((name, message)) = agent.host_error_data(object, DOM_EXCEPTION) {
            let record = ExceptionRecord {
                name: agent.heap.string(name).to_units(),
                message: agent.heap.string(message).to_units(),
            };
            return Ok(Some(HostRecord {
                interface: DOM_EXCEPTION,
                data: std::sync::Arc::new(record),
            }));
        }
        Ok(None)
    }

    fn is_platform_object(&mut self, agent: &mut Agent, object: ObjectId) -> bool {
        // Request, Response and Headers keep their state in a side table.
        super::with_page(agent, |agent, page| {
            Ok(agent.weak_map_get(page.fetch_records, Value::object(object)) != Value::UNDEFINED)
        })
        .unwrap_or(false)
    }

    fn transferable(&mut self, agent: &Agent, object: ObjectId) -> Option<bool> {
        super::messaging::transferable(agent, object)
            .or_else(|| super::streams::transferable(agent, object))
            .or_else(|| super::canvas::transferable(agent, object))
    }

    fn transfer(&mut self, agent: &mut Agent, object: ObjectId) -> Result<HostRecord, CloneError> {
        if super::messaging::transferable(agent, object).is_some() {
            return super::messaging::transfer(agent, object);
        }
        if super::streams::transferable(agent, object).is_some() {
            return super::streams::transfer(agent, object);
        }
        if super::canvas::transferable(agent, object).is_some() {
            return super::canvas::transfer(agent, object);
        }
        Err(CloneError::DataClone("object is not transferable".into()))
    }

    fn receive(&mut self, agent: &mut Agent, record: HostRecord) -> Result<Value, CloneError> {
        if record.interface == "MessagePort" {
            return super::messaging::receive(agent, &record);
        }
        if matches!(
            record.interface,
            "ReadableStream" | "WritableStream" | "TransformStream"
        ) {
            return super::streams::receive(agent, &record);
        }
        if record.interface == "ImageBitmap" {
            return super::canvas::receive(agent, &record);
        }
        Err(CloneError::DataClone(format!(
            "{} cannot be received here",
            record.interface
        )))
    }

    fn deserialize(&mut self, agent: &mut Agent, record: &HostRecord) -> Result<Value, CloneError> {
        if let Some(blob) = record.data.downcast_ref::<BlobRecord>() {
            if let Some(info) = &blob.file {
                return Ok(blob::file_from_bytes(
                    agent,
                    blob.bytes.clone(),
                    blob.media_type.clone(),
                    info.clone(),
                )?);
            }
            return Ok(blob::from_bytes(
                agent,
                blob.bytes.clone(),
                blob.media_type.clone(),
            )?);
        }
        if let Some(exception) = record.data.downcast_ref::<ExceptionRecord>() {
            let Some(prototype) = agent.host_interface_prototype(DOM_EXCEPTION) else {
                return Err(CloneError::DataClone(
                    "DOMException is not installed in this realm".into(),
                ));
            };
            let name = agent
                .heap
                .alloc_string(rustic_js::runtime::JsStr::from_units(&exception.name))?;
            let message = agent
                .heap
                .alloc_string(rustic_js::runtime::JsStr::from_units(&exception.message))?;
            return Ok(agent.new_host_error(DOM_EXCEPTION, prototype, name, message)?);
        }
        Err(CloneError::DataClone(format!(
            "{} cannot be deserialized here",
            record.interface
        )))
    }
}

/// The abrupt completion for a clone failure: script exceptions propagate,
/// anything else is a `DataCloneError` DOMException.
pub(super) fn clone_abrupt(agent: &mut Agent, error: CloneError) -> Abrupt {
    match error {
        CloneError::Abrupt(abrupt) => abrupt,
        CloneError::DataClone(message) => {
            match crate::dom_exception::new(agent, "DataCloneError", &message) {
                Ok(exception) => Abrupt::Throw(exception),
                Err(abrupt) => abrupt,
            }
        }
    }
}

/// `StructuredSerializeWithTransfer` with the page's host objects.
pub(super) fn serialize_with_transfer(
    agent: &mut Agent,
    value: Value,
    transfer: &[Value],
) -> JsResult<SerializedWithTransfer> {
    agent
        .structured_serialize_with_transfer(value, transfer, &mut PageCloneHost)
        .map_err(|error| clone_abrupt(agent, error))
}

/// `StructuredClone(value)` with no transfer list (used by `ReadableStreamTee`
/// `cloneForBranch2` for `Response.clone()`).
pub(super) fn clone_value(agent: &mut Agent, value: Value) -> JsResult<Value> {
    let serialized = serialize_with_transfer(agent, value, &[])?;
    let (cloned, _) = deserialize_with_transfer(agent, &serialized.value, serialized.transferred)?;
    Ok(cloned)
}

/// `StructuredDeserializeWithTransfer` into the current realm.
pub(super) fn deserialize_with_transfer(
    agent: &mut Agent,
    value: &Serialized,
    transferred: Vec<Transferred>,
) -> JsResult<(Value, Vec<Value>)> {
    agent
        .structured_deserialize_with_transfer(value, transferred, &mut PageCloneHost)
        .map_err(|error| clone_abrupt(agent, error))
}

/// The `transfer` member of a `StructuredSerializeOptions` dictionary.
pub(super) fn transfer_option(agent: &mut Agent, options: Value) -> JsResult<Vec<Value>> {
    if options.is_nullish() {
        return Ok(Vec::new());
    }
    let Some(object) = options.as_object() else {
        return agent.type_error("StructuredSerializeOptions must be an object");
    };
    let key = agent.heap.key("transfer")?;
    let transfer = agent.get(object, key)?;
    if transfer == Value::UNDEFINED {
        return Ok(Vec::new());
    }
    let mut list = Vec::new();
    agent.iterate_values(transfer, |agent, item| {
        if item.as_object().is_none() {
            return agent.type_error("transfer list members must be objects");
        }
        list.push(item);
        Ok(true)
    })?;
    Ok(list)
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    let global = agent.intrinsics.global;
    define_method(agent, global, "structuredClone", structured_clone, 1)
}

/// `structuredClone(value, options)`.
fn structured_clone(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return agent.type_error("structuredClone requires a value");
    }
    let value = args[0];
    let transfer = transfer_option(agent, args.get(1).copied().unwrap_or(Value::UNDEFINED))?;
    let serialized = serialize_with_transfer(agent, value, &transfer)?;
    let (value, _) = deserialize_with_transfer(agent, &serialized.value, serialized.transferred)?;
    Ok(value)
}
