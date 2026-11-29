//! Immutable byte data for the Window Blob interface and Fetch body mixin.

use std::rc::Rc;

use rustic_js::runtime::{Abrupt, Agent, ErrorKind, JsResult, ObjectId, Value};

use super::{
    events::{PrivateArray, define_method, with_root},
    fetch::settle,
    install_interface, prototype,
};
use crate::webidl::to_usv_string;

const BLOB: &str = "Blob";
const MAX_BYTES: usize = 32 * 1024 * 1024;
const MAX_PARTS: u32 = 65_536;
const TEXT: u8 = 0;
const ARRAY_BUFFER: u8 = 1;
const BYTES: u8 = 2;

pub(super) struct Data {
    pub(super) bytes: Vec<u8>,
    pub(super) media_type: String,
    /// Set for a `File`.
    pub(super) file: Option<FileInfo>,
}

/// A `File`'s name and modification time (FileAPI §4).
#[derive(Clone, Debug)]
pub(super) struct FileInfo {
    pub(super) name: String,
    /// Milliseconds since the Unix epoch.
    pub(super) last_modified: f64,
}

const FILE: &str = "File";
const FILE_LIST: &str = "FileList";

enum Part {
    Text(String),
    Buffer(ObjectId),
    Blob(Rc<Data>),
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        BLOB,
        None,
        construct,
        0,
        &[("size", "get size", size), ("type", "get type", media_type)],
        |agent, proto| {
            define_method(agent, proto, "slice", slice, 0)?;
            define_method(agent, proto, "text", read::<TEXT>, 0)?;
            define_method(agent, proto, "arrayBuffer", read::<ARRAY_BUFFER>, 0)?;
            define_method(agent, proto, "bytes", read::<BYTES>, 0)?;
            define_method(agent, proto, "stream", stream, 0)
        },
    )?;
    install_interface(
        agent,
        FILE,
        Some(BLOB),
        construct_file,
        2,
        &[
            ("name", "get name", file_name),
            ("lastModified", "get lastModified", file_last_modified),
            (
                "webkitRelativePath",
                "get webkitRelativePath",
                file_relative_path,
            ),
        ],
        |_, _| Ok(()),
    )?;
    install_interface(
        agent,
        FILE_LIST,
        None,
        super::illegal_constructor,
        0,
        &[("length", "get length", file_list_length)],
        |agent, proto| define_method(agent, proto, "item", file_list_item, 1),
    )
}

pub(super) fn find(agent: &Agent, value: Value) -> Option<Rc<Data>> {
    agent.host_state(value.as_object()?, BLOB)
}

fn state(agent: &mut Agent, value: Value) -> JsResult<Rc<Data>> {
    match find(agent, value) {
        Some(data) => Ok(data),
        None => agent.type_error("invalid Blob receiver"),
    }
}

pub(super) fn from_bytes(agent: &mut Agent, bytes: Vec<u8>, media_type: String) -> JsResult<Value> {
    let prototype = prototype(agent, BLOB)?;
    store(agent, prototype, bytes, media_type, None)
}

/// A new `File` in the current realm.
pub(super) fn file_from_bytes(
    agent: &mut Agent,
    bytes: Vec<u8>,
    media_type: String,
    info: FileInfo,
) -> JsResult<Value> {
    let prototype = prototype(agent, FILE)?;
    store(agent, prototype, bytes, media_type, Some(info))
}

fn store(
    agent: &mut Agent,
    prototype: ObjectId,
    bytes: Vec<u8>,
    media_type: String,
    file: Option<FileInfo>,
) -> JsResult<Value> {
    if bytes.len() > MAX_BYTES {
        return Err(agent.throw(ErrorKind::RangeError, "Blob exceeds byte limit"));
    }
    let footprint = bytes.capacity()
        + media_type.capacity()
        + file.as_ref().map_or(0, |file| file.name.capacity());
    // A File is a Blob with a name: Blob's methods read the same state.
    Ok(Value::object(agent.new_host_state(
        BLOB,
        prototype,
        Data {
            bytes,
            media_type,
            file,
        },
        footprint,
    )?))
}

fn construct(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(target) = agent.new_target() else {
        return agent.type_error("Blob requires construction");
    };
    let input = args.first().copied().unwrap_or(Value::UNDEFINED);
    let options = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let retained = PrivateArray::new(agent, &[])?;
    with_root(agent, retained.value(), |agent| {
        let parts = blob_parts(agent, input, retained)?;
        let (native, _, content_type) = read_options(agent, options, false)?;
        let prototype = agent.host_prototype_from_new_target(BLOB, target)?;
        let bytes = collect(agent, parts, native)?;
        store(agent, prototype, bytes, content_type, None)
    })
}

/// `new File(fileBits, fileName, options)` (FileAPI §4.1).
fn construct_file(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(target) = agent.new_target() else {
        return agent.type_error("File requires construction");
    };
    if args.len() < 2 {
        return agent.type_error("File requires fileBits and fileName");
    }
    let options = args.get(2).copied().unwrap_or(Value::UNDEFINED);
    let retained = PrivateArray::new(agent, &[])?;
    with_root(agent, retained.value(), |agent| {
        let parts = blob_parts(agent, args[0], retained)?;
        let name = to_usv_string(agent, args[1])?;
        let (native, last_modified, content_type) = read_options(agent, options, true)?;
        let last_modified = match last_modified {
            Some(time) => time,
            None => std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0.0, |elapsed| elapsed.as_millis() as f64),
        };
        let prototype = agent.host_prototype_from_new_target(FILE, target)?;
        let bytes = collect(agent, parts, native)?;
        let info = FileInfo {
            name,
            last_modified,
        };
        store(agent, prototype, bytes, content_type, Some(info))
    })
}

/// The `sequence<BlobPart>` conversion; buffers and Blobs are kept in
/// `retained` while later parts run script.
fn blob_parts(agent: &mut Agent, input: Value, retained: PrivateArray) -> JsResult<Vec<Part>> {
    let mut parts = Vec::new();
    let mut text_bytes = 0;
    if input == Value::UNDEFINED {
        return Ok(parts);
    }
    agent.iterate_values(input, |agent, value| {
        if parts.len() >= MAX_PARTS as usize {
            return Err(agent.throw(ErrorKind::RangeError, "Blob exceeds part limit"));
        }
        let part = if let Some(blob) = find(agent, value) {
            retained.set(agent, parts.len() as u32, value)?;
            Part::Blob(blob)
        } else if agent.is_web_buffer_source(value) {
            let source = agent.web_unshared_buffer_source(value)?;
            retained.set(agent, parts.len() as u32, value)?;
            Part::Buffer(source)
        } else {
            let text = to_usv_string(agent, value)?;
            text_bytes += text.len();
            check_size(agent, text_bytes)?;
            Part::Text(text)
        };
        parts.try_reserve(1).map_err(|_| Abrupt::OutOfMemory)?;
        parts.push(part);
        Ok(true)
    })?;
    Ok(parts)
}

/// `BlobPropertyBag` (or `FilePropertyBag` when `file`): native line
/// endings, `lastModified` and the normalized type, read in member order.
fn read_options(
    agent: &mut Agent,
    options: Value,
    file: bool,
) -> JsResult<(bool, Option<f64>, String)> {
    if options.is_nullish() {
        return Ok((false, None, String::new()));
    }
    let Some(options) = options.as_object() else {
        return agent.type_error("Blob options must be a dictionary");
    };
    let endings = agent.heap.key("endings")?;
    let endings = agent.get(options, endings)?;
    let native = if endings == Value::UNDEFINED {
        false
    } else {
        let endings = to_usv_string(agent, endings)?;
        match endings.as_str() {
            "transparent" => false,
            "native" => true,
            _ => return agent.type_error("invalid Blob endings"),
        }
    };
    let mut last_modified = None;
    if file {
        let key = agent.heap.key("lastModified")?;
        let value = agent.get(options, key)?;
        if value != Value::UNDEFINED {
            // `long long`: ToNumber, truncate, wrap into the 64-bit range.
            let number = agent.to_number(value)?;
            last_modified = Some(if number.is_finite() {
                number.trunc() + 0.0
            } else {
                0.0
            });
        }
    }
    let content_type = agent.heap.key("type")?;
    let content_type = agent.get(options, content_type)?;
    Ok((native, last_modified, normalize_type(agent, content_type)?))
}

fn normalize_type(agent: &mut Agent, input: Value) -> JsResult<String> {
    if input == Value::UNDEFINED {
        return Ok(String::new());
    }
    let mut text = to_usv_string(agent, input)?;
    if text.bytes().any(|byte| !(b' '..=b'~').contains(&byte)) {
        text.clear();
    }
    text.make_ascii_lowercase();
    Ok(text)
}

fn check_size(agent: &mut Agent, size: usize) -> JsResult<()> {
    if size > MAX_BYTES {
        return Err(agent.throw(ErrorKind::RangeError, "Blob exceeds byte limit"));
    }
    Ok(())
}

fn collect(agent: &mut Agent, parts: Vec<Part>, native: bool) -> JsResult<Vec<u8>> {
    let mut total = 0_usize;
    for part in &parts {
        agent.check_native_work()?;
        let length = match part {
            Part::Blob(data) => data.bytes.len(),
            Part::Buffer(source) => agent.web_buffer_bytes(*source).len(),
            Part::Text(text) if native => native_bytes(text.as_bytes()).count(),
            Part::Text(text) => text.len(),
        };
        total = total.checked_add(length).ok_or(Abrupt::OutOfMemory)?;
        check_size(agent, total)?;
    }
    agent.with_host_memory(total, |agent| {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(total)
            .map_err(|_| Abrupt::OutOfMemory)?;
        for part in parts {
            match part {
                Part::Blob(data) => bytes.extend_from_slice(&data.bytes),
                Part::Buffer(source) => bytes.extend_from_slice(&agent.web_buffer_bytes(source)),
                Part::Text(text) if native => bytes.extend(native_bytes(text.as_bytes())),
                Part::Text(text) => bytes.extend(text.into_bytes()),
            }
        }
        Ok(bytes)
    })
}

fn native_bytes(bytes: &[u8]) -> impl Iterator<Item = u8> + '_ {
    const NEWLINE: &[u8] = if cfg!(windows) { b"\r\n" } else { b"\n" };
    bytes
        .iter()
        .enumerate()
        .flat_map(|(index, byte)| match *byte {
            b'\n' if index != 0 && bytes[index - 1] == b'\r' => &[],
            b'\r' | b'\n' => NEWLINE,
            _ => std::slice::from_ref(byte),
        })
        .copied()
}

fn size(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(state(agent, this)?.bytes.len() as f64))
}

fn media_type(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let data = state(agent, this)?;
    agent.string(&data.media_type)
}

fn slice_index(agent: &mut Agent, input: Value, length: usize, default: usize) -> JsResult<usize> {
    if input == Value::UNDEFINED {
        return Ok(default);
    }
    let number = agent.to_number(input)?;
    // [Clamp] rounds ties to even. Bounds outside the Blob range also
    // cover the long long precision limit and infinities.
    let mut number = if number.is_nan() {
        0.0
    } else {
        number.round_ties_even()
    };
    if number < 0.0 {
        number += length as f64;
    }
    Ok(number.clamp(0.0, length as f64) as usize)
}

fn slice(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let data = state(agent, this)?;
    let arg = |index| args.get(index).copied().unwrap_or(Value::UNDEFINED);
    let start = slice_index(agent, arg(0), data.bytes.len(), 0)?;
    let end = slice_index(agent, arg(1), data.bytes.len(), data.bytes.len())?.max(start);
    let content_type = normalize_type(agent, arg(2))?;
    let bytes = agent.with_host_memory(end - start, |_| {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(end - start)
            .map_err(|_| Abrupt::OutOfMemory)?;
        bytes.extend_from_slice(&data.bytes[start..end]);
        Ok(bytes)
    })?;
    from_bytes(agent, bytes, content_type)
}

fn read<const FORMAT: u8>(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let promise = agent.new_host_promise()?;
    let outcome = (|| {
        let data = state(agent, this)?;
        let owner = this.as_object().expect("Blob receiver");
        match FORMAT {
            TEXT => agent.string(&rustic_encoding::utf8_decode(&data.bytes)),
            ARRAY_BUFFER => agent.new_web_array_buffer(owner, &data.bytes),
            _ => agent.new_web_uint8_array(owner, &data.bytes),
        }
    })();
    settle(agent, promise, outcome)?;
    Ok(Value::object(promise))
}

/// Bytes handed to a `ReadableStream` per pull by `Blob.stream()` and
/// Fetch bodies.
pub(super) const STREAM_CHUNK: usize = 64 * 1024;

/// A native stream source over immutable bytes, read in chunks.
pub(super) struct BytesSource {
    data: Rc<Data>,
    offset: std::cell::Cell<usize>,
}

impl BytesSource {
    pub(super) fn new(data: Rc<Data>) -> Self {
        BytesSource {
            data,
            offset: std::cell::Cell::new(0),
        }
    }
}

impl super::streams::ReadableSource for BytesSource {
    fn pull(&self, _: &mut Agent) -> JsResult<Option<Vec<u8>>> {
        let offset = self.offset.get();
        let bytes = &self.data.bytes;
        if offset >= bytes.len() {
            return Ok(None);
        }
        let end = bytes.len().min(offset + STREAM_CHUNK);
        self.offset.set(end);
        Ok(Some(bytes[offset..end].to_vec()))
    }
}

/// `Blob.prototype.stream()` (File API §3.3.4): a byte stream of the
/// blob's data.
fn stream(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let data = state(agent, receiver)?;
    super::streams::new_readable_from_source(agent, Rc::new(BytesSource::new(data)))
}

fn file_info(agent: &mut Agent, this: Value) -> JsResult<FileInfo> {
    match find(agent, this).and_then(|data| data.file.clone()) {
        Some(info) => Ok(info),
        None => agent.type_error("invalid File receiver"),
    }
}

fn file_name(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let info = file_info(agent, this)?;
    agent.string(&info.name)
}

fn file_last_modified(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(file_info(agent, this)?.last_modified))
}

fn file_relative_path(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    file_info(agent, this)?;
    agent.string("")
}

/// `FileList`: no file inputs fill one yet, so every list is empty.
fn file_list_length(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    file_list(agent, this)?;
    Ok(Value::number(0.0))
}

fn file_list_item(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    file_list(agent, this)?;
    let index = super::required_arg(agent, args, 0)?;
    agent.to_number(index)?;
    Ok(Value::NULL)
}

fn file_list(agent: &mut Agent, this: Value) -> JsResult<()> {
    match this.as_object() {
        Some(object) if agent.host_state::<()>(object, FILE_LIST).is_some() => Ok(()),
        _ => agent.type_error("invalid FileList receiver"),
    }
}
