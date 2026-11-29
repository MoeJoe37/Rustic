//! Promise and buffer operations that Web IDL hosts need for Streams and
//! structured serialization: "upon settlement" reactions with native
//! handlers, "mark as handled" for settled promises, buffer-view slots,
//! `TransferArrayBuffer` and view construction in the current realm.

use super::buffer::ElementKind;
use super::promise::{Capability, new_capability, perform_then, promise_resolve};
use super::typed_array::{length_of, view_of};
use crate::runtime::agent::{Agent, ErrorKind, JsResult};
use crate::runtime::object::{Class, Internal, Object};
use crate::runtime::value::{ObjectId, Value};

/// The element type of a typed array, or a `DataView`, for hosts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebViewKind {
    /// A `DataView`.
    DataView,
    /// A typed array; the index is the constructor's position in
    /// `Int8, Uint8, Uint8Clamped, Int16, Uint16, Int32, Uint32, Float16,
    /// Float32, Float64, BigInt64, BigUint64`.
    Typed(u8),
}

/// The internal slots of an `ArrayBufferView` as a host reads them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WebView {
    /// `[[ViewedArrayBuffer]]`.
    pub buffer: ObjectId,
    /// `[[ByteOffset]]`.
    pub byte_offset: usize,
    /// The current byte length; zero when detached or out of bounds.
    pub byte_length: usize,
    /// Bytes per element (one for a `DataView`).
    pub element_size: usize,
    /// The constructor kind.
    pub kind: WebViewKind,
}

impl WebView {
    /// The view's length in elements.
    pub fn element_length(&self) -> usize {
        self.byte_length / self.element_size
    }
}

impl Agent {
    /// "A promise resolved with" `value` (`PromiseResolve(%Promise%, v)`).
    ///
    /// Unlike `PromiseResolve`, a promise argument is not returned as is:
    /// Web IDL calls the resolve function, so a thenable is adopted in a
    /// later job (two extra ticks), as the WPT timing tests expect.
    pub fn promise_resolved_with(&mut self, value: Value) -> JsResult<ObjectId> {
        let promise = self.new_host_promise()?;
        self.resolve_host_promise(promise, value)?;
        Ok(promise)
    }

    /// Web IDL conversion of a JS value to a `Promise<T>`: `PromiseResolve`
    /// with %Promise%, so an intrinsic promise is returned unchanged.
    pub fn promise_from_value(&mut self, value: Value) -> JsResult<ObjectId> {
        let intrinsic = Value::object(self.intrinsics.promise);
        let promise = promise_resolve(self, intrinsic, value)?;
        Ok(promise
            .as_object()
            .expect("PromiseResolve returns a promise"))
    }

    /// "A promise rejected with" `reason`.
    pub fn promise_rejected_with(&mut self, reason: Value) -> JsResult<ObjectId> {
        let promise = self.new_host_promise()?;
        self.reject_host_promise(promise, reason);
        Ok(promise)
    }

    /// "Upon settlement of" an intrinsic promise: `PerformPromiseThen`
    /// with no derived promise. Non-callable handlers pass the value on.
    pub fn upon_host_promise(
        &mut self,
        promise: ObjectId,
        on_fulfilled: Value,
        on_rejected: Value,
    ) -> JsResult<()> {
        perform_then(self, promise, on_fulfilled, on_rejected, None)
    }

    /// Web IDL "react to" a promise: the derived intrinsic promise
    /// resolves with what the handler returns.
    pub fn then_host_promise(
        &mut self,
        promise: ObjectId,
        on_fulfilled: Value,
        on_rejected: Value,
    ) -> JsResult<ObjectId> {
        let intrinsic = Value::object(self.intrinsics.promise);
        let capability: Capability = new_capability(self, intrinsic)?;
        let derived = capability.promise;
        perform_then(self, promise, on_fulfilled, on_rejected, Some(capability))?;
        Ok(derived.as_object().expect("an intrinsic capability"))
    }

    /// Web IDL "mark as handled" for a promise in any state. A rejection
    /// the host has not taken yet is withdrawn, so it is never reported.
    pub fn set_promise_handled(&mut self, promise: ObjectId) {
        if self.promise_is_handled(promise) != Some(false) {
            return;
        }
        if self.promise_rejected(promise).is_none() {
            self.mark_promise_handled(promise);
            return;
        }
        super::promise::mark_settled_handled(self, promise);
    }

    /// The slots of an `ArrayBufferView`, or `None` for any other value.
    pub fn web_view(&self, value: Value) -> Option<WebView> {
        let object = value.as_object()?;
        if let Some(view) = view_of(self, object) {
            let byte_length = length_of(self, &view).map_or(0, |len| len * view.kind.size());
            return Some(WebView {
                buffer: view.buffer,
                byte_offset: view.offset,
                byte_length,
                element_size: view.kind.size(),
                kind: WebViewKind::Typed(u8::try_from(view.kind.index()).expect("twelve kinds")),
            });
        }
        match self.heap.object(object).internal() {
            Some(Internal::DataView {
                buffer,
                offset,
                length,
            }) => {
                let available = self.buffer_len(*buffer);
                let byte_length = match (available, length) {
                    (Some(total), Some(length)) if offset + length <= total => *length,
                    (Some(total), None) if *offset <= total => total - offset,
                    _ => 0,
                };
                Some(WebView {
                    buffer: *buffer,
                    byte_offset: *offset,
                    byte_length,
                    element_size: 1,
                    kind: WebViewKind::DataView,
                })
            }
            _ => None,
        }
    }

    /// Whether `buffer` is an ArrayBuffer (not shared).
    pub fn is_array_buffer(&self, value: Value) -> bool {
        value
            .as_object()
            .and_then(|o| self.buffer_data(o))
            .is_some_and(|data| !data.shared)
    }

    /// `IsDetachedBuffer`. Non-buffers report `false`.
    pub fn is_detached_buffer(&self, buffer: ObjectId) -> bool {
        self.buffer_data(buffer)
            .is_some_and(|data| data.bytes.is_none() && data.wasm_owner().is_none())
            && self.array_buffer_bytes(buffer).is_none()
    }

    /// The byte length of an attached ArrayBuffer, zero when detached.
    pub fn web_buffer_length(&self, buffer: ObjectId) -> usize {
        self.buffer_len(buffer).unwrap_or(0)
    }

    /// Whether the buffer can be transferred (`CanTransferArrayBuffer`
    /// minus the detach key, which hosts never set).
    pub fn can_transfer_array_buffer(&self, buffer: ObjectId) -> bool {
        self.buffer_data(buffer).is_some_and(|data| {
            !data.shared && !data.immutable && data.bytes.is_some() && data.wasm_owner().is_none()
        })
    }

    /// `TransferArrayBuffer(O)`: a new fixed-length ArrayBuffer in the
    /// current realm takes the bytes and `buffer` is detached. A buffer
    /// that cannot be transferred is a TypeError.
    pub fn transfer_array_buffer(&mut self, buffer: ObjectId) -> JsResult<ObjectId> {
        if !self.can_transfer_array_buffer(buffer) {
            return self.type_error("the ArrayBuffer cannot be transferred");
        }
        let target = self.new_array_buffer(0)?;
        let length = self.buffer_len(buffer).unwrap_or(0);
        self.heap.charge(length)?;
        let bytes = self
            .buffer_data_mut_for_host(buffer)
            .and_then(|data| data.bytes.take())
            .unwrap_or_default();
        if let Some(data) = self.buffer_data_mut_for_host(target) {
            data.bytes = Some(bytes);
        }
        Ok(target)
    }

    /// Copy `length` bytes between attached ArrayBuffers, as
    /// `CopyDataBlockBytes` does. The caller checked both ranges.
    pub fn copy_web_buffer_bytes(
        &mut self,
        target: ObjectId,
        target_offset: usize,
        source: ObjectId,
        source_offset: usize,
        length: usize,
    ) -> JsResult<()> {
        if length == 0 {
            return Ok(());
        }
        let copied = self.array_buffer_bytes(source).map(|bytes| {
            source_offset
                .checked_add(length)
                .filter(|&end| end <= bytes.len())
                .map(|end| bytes[source_offset..end].to_vec())
        });
        let copy = match copied {
            None => return self.type_error("the source buffer is detached"),
            Some(None) => {
                return Err(self.throw(ErrorKind::RangeError, "source range is out of bounds"));
            }
            Some(Some(copy)) => copy,
        };
        let target_length = self.buffer_len(target);
        if target_offset
            .checked_add(length)
            .is_none_or(|end| Some(end) > target_length)
        {
            return Err(self.throw(ErrorKind::RangeError, "target range is out of bounds"));
        }
        self.require_mutable_buffer(target)?;
        self.buffer_data_mut_for_host(target)
            .expect("an attached buffer")
            .write(|bytes| bytes[target_offset..target_offset + length].copy_from_slice(&copy));
        Ok(())
    }

    /// Construct a view of `kind` over `buffer` with the current realm's
    /// intrinsic constructor. `length` counts elements (bytes for a
    /// `DataView`). The caller checked the range.
    pub fn new_web_view(
        &mut self,
        kind: WebViewKind,
        buffer: ObjectId,
        byte_offset: usize,
        length: usize,
    ) -> JsResult<ObjectId> {
        let element_size = match kind {
            WebViewKind::DataView => 1,
            WebViewKind::Typed(index) => ElementKind::ALL
                .get(usize::from(index))
                .map_or(1, |kind| kind.size()),
        };
        let total = self.buffer_len(buffer).unwrap_or(0);
        let fits = length
            .checked_mul(element_size)
            .and_then(|bytes| bytes.checked_add(byte_offset))
            .is_some_and(|end| end <= total);
        if !fits || byte_offset % element_size != 0 {
            return Err(self.throw(ErrorKind::RangeError, "the view is outside the buffer"));
        }
        self.heap.charge(size_of::<crate::runtime::Extra>())?;
        let object = match kind {
            WebViewKind::DataView => {
                let mut object =
                    Object::new(Class::DataView, Some(self.intrinsics.data_view_prototype));
                object.extra_mut().internal = Some(Internal::DataView {
                    buffer,
                    offset: byte_offset,
                    length: Some(length),
                });
                object
            }
            WebViewKind::Typed(index) => {
                let Some(&kind) = ElementKind::ALL.get(usize::from(index)) else {
                    return self.type_error("unknown typed array kind");
                };
                let prototype = self.intrinsics.typed_array_prototypes[kind.index()];
                let mut object = Object::new(Class::TypedArray, Some(prototype));
                object.set_flag(crate::runtime::object::FLAG_EXOTIC, true);
                object.extra_mut().internal = Some(Internal::TypedArray {
                    buffer,
                    kind,
                    offset: byte_offset,
                    length: Some(length),
                });
                object
            }
        };
        Ok(self.heap.alloc_object(object)?)
    }
}

impl Agent {
    /// `GetIterator(obj, async)`: the iterator and its `next` method,
    /// wrapping a sync iterator with `CreateAsyncFromSyncIterator`.
    pub fn web_async_iterator(&mut self, value: Value) -> JsResult<(Value, Value)> {
        self.get_async_iterator(value)
    }

    /// `%AsyncIteratorPrototype%`.
    pub fn async_iterator_prototype(&mut self) -> JsResult<ObjectId> {
        let generator = self.intrinsics.async_generator_prototype;
        match self.get_prototype_of(generator)? {
            Some(prototype) => Ok(prototype),
            None => self.type_error("%AsyncIteratorPrototype% is missing"),
        }
    }
}
