//! Realm-owned host interfaces and GC-traced slots for host exceptions.

use std::any::Any;
use std::rc::Rc;

use super::agent::{Agent, JsResult, NativeFn};
use super::builtins::new_constructor;
use super::heap::OutOfMemory;
use super::object::{
    Class, FLAG_EXOTIC, FLAG_IMMUTABLE_PROTO, Internal, Object, PropertyDescriptor,
};
use super::shape::PropertyKey;
use super::value::{ObjectId, StringId, Value};

/// Visit JS-owned edges without running script or mutating the heap.
pub type TraceHostState = fn(&dyn Any, &mut dyn FnMut(Value));

/// Account for the entry and spare capacity in the host prototype table.
pub(crate) const HOST_INTERFACE_BYTES: usize =
    size_of::<((u16, &'static str), ObjectId)>() + size_of::<usize>();

impl Agent {
    /// Create a non-constructing native function with GC-traced private values.
    pub fn new_host_closure(
        &mut self,
        behavior: NativeFn,
        name: &str,
        length: u32,
        captures: &[Value],
    ) -> JsResult<ObjectId> {
        let bytes = captures
            .len()
            .checked_mul(size_of::<Value>())
            .and_then(|bytes| bytes.checked_add(size_of::<super::object::Extra>()))
            .ok_or(OutOfMemory)?;
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(captures.len())
            .map_err(|_| OutOfMemory)?;
        slots.extend_from_slice(captures);
        let function = self.new_native_function(behavior, name, length)?;
        self.heap.charge(bytes)?;
        self.heap.object_mut(function).extra_mut().internal =
            Some(Internal::Captures(slots.into_boxed_slice()));
        Ok(function)
    }

    /// Read a private captured value of the currently running native function.
    pub fn host_capture(&self, index: usize) -> Value {
        self.active_function()
            .and_then(|function| match self.heap.object(function).internal() {
                Some(Internal::Captures(values)) => values.get(index).copied(),
                _ => None,
            })
            .unwrap_or(Value::UNDEFINED)
    }

    /// Allocate a branded ordinary object with bounded, JS-reference-free
    /// native state. `extra_bytes` covers any storage owned by the state
    /// beyond the value itself. The object owns the state until collection.
    pub fn new_host_state<T: Any>(
        &mut self,
        interface: &'static str,
        prototype: ObjectId,
        state: T,
        extra_bytes: usize,
    ) -> JsResult<ObjectId> {
        self.new_traced_host_state(interface, prototype, state, extra_bytes, None)
    }

    /// Allocate branded native state whose visitor reports its live JS values.
    /// The visitor runs during marking and must neither reenter the agent nor
    /// mutate the traced state.
    pub fn new_traced_host_state<T: Any>(
        &mut self,
        interface: &'static str,
        prototype: ObjectId,
        state: T,
        extra_bytes: usize,
        trace: Option<TraceHostState>,
    ) -> JsResult<ObjectId> {
        let bytes = size_of::<T>()
            .checked_add(2 * size_of::<usize>())
            .and_then(|bytes| bytes.checked_add(extra_bytes))
            .ok_or(OutOfMemory)?;
        let charge = bytes
            .checked_add(size_of::<super::object::Extra>())
            .ok_or(OutOfMemory)?;
        self.heap.charge(charge)?;
        let mut object = Object::new(Class::Ordinary, Some(prototype));
        let traced = trace.is_some();
        object.extra_mut().internal = Some(Internal::HostState {
            interface,
            state: Rc::new(state),
            bytes,
            trace,
        });
        let id = self.heap.alloc_object(object)?;
        if traced {
            // Its state changes behind a shared `Rc`, past the write
            // barrier: the collectors always rescan it (ADR 0116).
            self.heap.traced_states.push(id.0);
        }
        Ok(id)
    }

    /// Read native state for this exact interface. The caller must keep
    /// the receiver live while it uses the returned reference.
    pub fn host_state<T: Any>(&self, object: ObjectId, interface: &'static str) -> Option<Rc<T>> {
        match self.heap.object(object).internal() {
            Some(Internal::HostState {
                interface: brand,
                state,
                ..
            }) if *brand == interface => Rc::clone(state).downcast().ok(),
            _ => None,
        }
    }

    /// Append repeated values atomically to a private, dense host array.
    /// The caller must keep the array private and its elements contiguous.
    pub fn append_host_array(&mut self, array: ObjectId, count: u32, value: Value) -> JsResult<()> {
        let object = self.heap.object(array);
        assert!(object.class == Class::Array && object.sparse().is_none());
        assert_eq!(object.elements.len(), object.length as usize);
        let length = object.length.checked_add(count).ok_or(OutOfMemory)?;
        let count = count as usize;
        let bytes = count.checked_mul(size_of::<Value>()).ok_or(OutOfMemory)?;
        let work = if length as usize > object.elements.capacity() {
            length as usize
        } else {
            count
        };
        self.spend_native_work(work as u64)?;
        self.heap.charge(bytes)?;
        let object = self.heap.object_mut(array);
        if object.elements.try_reserve_exact(count).is_err() {
            let _ = self.heap.budget.release(bytes);
            return Err(OutOfMemory.into());
        }
        object.elements.resize(length as usize, value);
        object.length = length;
        Ok(())
    }

    /// Run a host operation with `bytes` of temporary storage charged to
    /// this heap until the operation returns. The caller reserves fallibly.
    pub fn with_host_memory<T>(
        &mut self,
        bytes: usize,
        work: impl FnOnce(&mut Self) -> JsResult<T>,
    ) -> JsResult<T> {
        self.heap.charge_transient(bytes)?;
        let result = work(self);
        self.heap.release_transient(bytes);
        result
    }

    /// The current realm's host interface prototype, if installed.
    pub fn host_interface_prototype(&self, interface: &'static str) -> Option<ObjectId> {
        self.heap
            .host_interfaces
            .get(&(self.heap.realm, interface))
            .copied()
    }

    /// Link a constructor to a fresh prototype and install the interface in
    /// the running realm. `initialize` completes the constructor before it
    /// is published. Repeated installation leaves the original interface
    /// and any script changes to the global binding intact.
    pub fn install_host_interface(
        &mut self,
        interface: &'static str,
        behavior: NativeFn,
        length: u32,
        prototype: ObjectId,
        initialize: impl FnOnce(&mut Self, ObjectId) -> JsResult<()>,
    ) -> JsResult<()> {
        self.install_host_interface_on(
            self.intrinsics.global,
            interface,
            behavior,
            length,
            prototype,
            initialize,
        )
    }

    /// Install a host constructor on a namespace and retain its intrinsic
    /// prototype under a qualified name such as `Namespace.Constructor`.
    pub fn install_host_interface_on(
        &mut self,
        target: ObjectId,
        interface: &'static str,
        behavior: NativeFn,
        length: u32,
        prototype: ObjectId,
        initialize: impl FnOnce(&mut Self, ObjectId) -> JsResult<()>,
    ) -> JsResult<()> {
        if self.host_interface_prototype(interface).is_some() {
            return Ok(());
        }
        let name = interface.rsplit('.').next().expect("an interface name");
        let constructor = new_constructor(self, name, behavior, length, prototype)?;
        initialize(self, constructor)?;
        let key = self.heap.key(name)?;
        self.heap
            .host_interfaces
            .try_reserve(1)
            .map_err(|_| OutOfMemory)?;
        self.heap.charge(HOST_INTERFACE_BYTES)?;
        let published = self.define_property_or_throw(
            target,
            key,
            PropertyDescriptor::data_with(Value::object(constructor), true, false, true),
        );
        if published.is_err() {
            let _ = self.heap.budget.release(HOST_INTERFACE_BYTES);
            return published;
        }
        self.heap
            .host_interfaces
            .insert((self.heap.realm, interface), prototype);
        Ok(())
    }

    /// Obtain a constructed host instance's prototype. A non-object
    /// `target.prototype` falls back to the interface in the target's
    /// realm or, for a realm without that host interface, the active realm.
    pub fn host_prototype_from_new_target(
        &mut self,
        interface: &'static str,
        target: ObjectId,
    ) -> JsResult<ObjectId> {
        let key = PropertyKey::String(self.names.prototype);
        if let Some(prototype) = self.get(target, key)?.as_object() {
            return Ok(prototype);
        }
        let realm = self.function_realm(target)?;
        match self
            .heap
            .host_interfaces
            .get(&(realm, interface))
            .copied()
            .or_else(|| self.host_interface_prototype(interface))
        {
            Some(prototype) => Ok(prototype),
            None => self.type_error("host interface is not installed"),
        }
    }

    /// Allocate an object with `[[ErrorData]]` and the given prototype.
    pub fn new_error_object_with(&mut self, prototype: ObjectId) -> JsResult<ObjectId> {
        Ok(self
            .heap
            .alloc_object(Object::new(Class::Error, Some(prototype)))?)
    }

    /// Install the script-facing WindowProxy for the current realm before
    /// evaluating any page code. The target is the realm's existing global
    /// object, and only this realm's global this binding changes.
    pub fn install_window_proxy(&mut self, prototype: ObjectId) -> JsResult<ObjectId> {
        let window = self.intrinsics.global;
        if self.global_this() != window {
            return self.type_error("the realm already has a WindowProxy");
        }
        let mut proxy = Object::new(Class::Ordinary, Some(prototype));
        proxy.set_flag(FLAG_EXOTIC, true);
        proxy.extra_mut().internal = Some(Internal::WindowProxy(window));
        let proxy = self.heap.alloc_object(proxy)?;
        if !self.set_prototype_of(window, Some(prototype))? {
            return self.type_error("cannot set the Window prototype");
        }
        self.define_property_or_throw(
            window,
            PropertyKey::String(self.names.global_this),
            PropertyDescriptor::data_with(Value::object(proxy), true, false, true),
        )?;
        self.heap
            .object_mut(window)
            .set_flag(FLAG_IMMUTABLE_PROTO, true);
        self.set_global_this(proxy);
        Ok(proxy)
    }

    pub(crate) fn window_proxy_target(&self, proxy: ObjectId) -> ObjectId {
        let Some(Internal::WindowProxy(window)) = self.heap.object(proxy).internal() else {
            unreachable!("WindowProxy internal slot")
        };
        *window
    }

    /// Create a branded host exception with two private, traced strings.
    pub fn new_host_error(
        &mut self,
        interface: &'static str,
        prototype: ObjectId,
        name: StringId,
        message: StringId,
    ) -> JsResult<Value> {
        let mut object = Object::new(Class::Error, Some(prototype));
        object.extra_mut().internal = Some(Internal::HostError {
            interface,
            name,
            message,
        });
        Ok(Value::object(self.heap.alloc_object(object)?))
    }

    /// Read the private name and message of a host exception of this interface.
    pub fn host_error_data(
        &self,
        object: ObjectId,
        interface: &'static str,
    ) -> Option<(StringId, StringId)> {
        match self
            .heap
            .objects
            .try_get(object.0)
            .and_then(Object::internal)
        {
            Some(Internal::HostError {
                interface: own,
                name,
                message,
            }) if *own == interface => Some((*name, *message)),
            _ => None,
        }
    }
}

/// Agent-local host state that participates in automatic collections.
pub trait ExecutionHost: std::fmt::Debug {
    /// Collect the host and agent with the VM suspended at a safe point.
    /// The host calls [`Agent::collect_garbage_with`] with its tracer.
    /// A failure ends the run as an uncatchable abrupt completion.
    fn collect(&self, agent: &mut Agent) -> Result<(), OutOfMemory>;

    /// The concrete host state, for native binding operations.
    fn as_any(&self) -> &dyn std::any::Any;
}

impl Agent {
    /// Attach the agent's host before exposing host objects to script.
    pub fn attach_execution_host(&mut self, host: std::rc::Rc<dyn ExecutionHost>) -> JsResult<()> {
        if self.execution_host.is_some() {
            return self.type_error("an execution host is already attached");
        }
        self.execution_host = Some(host);
        // The host's joint collector is full and stop-the-world: stop
        // keeping generations (ADR 0116).
        self.heap.set_host_attached(true);
        Ok(())
    }

    /// The attached host, independently of the current realm.
    pub fn execution_host(&self) -> Option<std::rc::Rc<dyn ExecutionHost>> {
        self.execution_host.clone()
    }

    /// Collect at a safe point because the heap asked for it: one step of
    /// the generational collector (ADR 0116), or a full collection with
    /// the reference collector or through an execution host.
    pub(crate) fn collect_at_safe_point(&mut self) -> JsResult<()> {
        if let Some(host) = self.execution_host() {
            host.collect(self)?;
        } else if self.heap.generational_active() {
            self.gc_step(super::Roots::default());
        } else {
            self.collect_garbage(super::Roots::default());
        }
        Ok(())
    }

    /// Collect everything now at a safe point: an explicit request
    /// (`$262.gc()`, a host's request) gets a full collection whatever
    /// the mode.
    pub(crate) fn collect_full_at_safe_point(&mut self) -> JsResult<()> {
        if let Some(host) = self.execution_host() {
            host.collect(self)?;
        } else {
            self.collect_garbage(super::Roots::default());
        }
        Ok(())
    }
}
