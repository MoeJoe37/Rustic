//! WebGPU JavaScript bindings (`graphics.webgpu`).
//!
//! Exposes `navigator.gpu` (`GPU`), `GPUAdapter`, `GPUAdapterInfo`,
//! `GPUSupportedLimits`, `GPUDevice`, `GPUQueue`, `GPUBuffer`, `GPUTexture`,
//! `GPUShaderModule`, `GPUBindGroupLayout`, `GPUBindGroup`,
//! `GPUComputePipeline`, `GPURenderPipeline`, `GPUCommandEncoder`,
//! `GPUComputePassEncoder`, `GPURenderPassEncoder`, `GPUCommandBuffer`, and
//! global constant namespaces `GPUBufferUsage`, `GPUTextureUsage`,
//! `GPUShaderStage`, and `GPUMapMode`.
//!
//! Per ADR 0068 (GPU process boundary), `rustic-bindings` does not link
//! `rustic-gpu` directly; this module validates WebGPU descriptors, WGSL
//! structure, alignment, bounds, and resource budgets in the content realm
//! before dispatching commands across the GPU boundary.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use rustic_js::runtime::{
    Abrupt, Agent, ErrorKind, HostRoot, JsResult, ObjectId, PropertyDescriptor, Value,
};

fn range_error(agent: &mut Agent, message: &str) -> JsResult<Value> {
    let err = agent.new_error(ErrorKind::RangeError, message)?;
    Err(Abrupt::Throw(err))
}

use crate::dom_exception;
use crate::webidl::{DomStringConversion, to_dom_string};

use super::events::define_method;
use super::{illegal_constructor, install_interface, prototype, required_arg, with_page};

const GPU: &str = "GPU";
const GPU_ADAPTER: &str = "GPUAdapter";
const GPU_ADAPTER_INFO: &str = "GPUAdapterInfo";
const GPU_SUPPORTED_LIMITS: &str = "GPUSupportedLimits";
const GPU_DEVICE: &str = "GPUDevice";
const GPU_QUEUE: &str = "GPUQueue";
const GPU_BUFFER: &str = "GPUBuffer";
const GPU_TEXTURE: &str = "GPUTexture";
const GPU_SHADER_MODULE: &str = "GPUShaderModule";
const GPU_BIND_GROUP_LAYOUT: &str = "GPUBindGroupLayout";
const GPU_BIND_GROUP: &str = "GPUBindGroup";
const GPU_COMPUTE_PIPELINE: &str = "GPUComputePipeline";
const GPU_RENDER_PIPELINE: &str = "GPURenderPipeline";
const GPU_COMMAND_ENCODER: &str = "GPUCommandEncoder";
const GPU_COMPUTE_PASS_ENCODER: &str = "GPUComputePassEncoder";
const GPU_RENDER_PASS_ENCODER: &str = "GPURenderPassEncoder";
const GPU_COMMAND_BUFFER: &str = "GPUCommandBuffer";

// `GPUBufferUsage` constants.
const BUF_MAP_READ: u32 = 0x0001;
const BUF_MAP_WRITE: u32 = 0x0002;
const BUF_COPY_SRC: u32 = 0x0004;
const BUF_COPY_DST: u32 = 0x0008;
const BUF_INDEX: u32 = 0x0010;
const BUF_VERTEX: u32 = 0x0020;
const BUF_UNIFORM: u32 = 0x0040;
const BUF_STORAGE: u32 = 0x0080;
const BUF_INDIRECT: u32 = 0x0100;
const BUF_QUERY_RESOLVE: u32 = 0x0200;
const BUF_ALL: u32 = 0x03FF;

// `GPUTextureUsage` constants.
const TEX_COPY_SRC: u32 = 0x01;
const TEX_COPY_DST: u32 = 0x02;
const TEX_TEXTURE_BINDING: u32 = 0x04;
const TEX_STORAGE_BINDING: u32 = 0x08;
const TEX_RENDER_ATTACHMENT: u32 = 0x10;
const TEX_ALL: u32 = 0x1F;

// `GPUShaderStage` constants.
const STAGE_VERTEX: u32 = 0x1;
const STAGE_FRAGMENT: u32 = 0x2;
const STAGE_COMPUTE: u32 = 0x4;

// `GPUMapMode` constants.
const MAP_READ: u32 = 0x1;
const MAP_WRITE: u32 = 0x2;

// Strict bounded device limits for content scripts.
const MAX_BUFFER_SIZE: u64 = 16 * 1024 * 1024;
const MAX_TEXTURE_DIM_2D: u32 = 8192;
const MAX_TEXTURE_LAYERS: u32 = 256;
const MAX_BIND_GROUPS: u32 = 4;
const MAX_BINDINGS_PER_GROUP: u32 = 16;
const MAX_SHADER_BYTES: usize = 256 * 1024;
const MAX_SHADER_NESTING: usize = 64;
const MAX_WORKGROUP_X: u32 = 256;
const MAX_WORKGROUP_Y: u32 = 256;
const MAX_WORKGROUP_Z: u32 = 64;
const MAX_WORKGROUP_INVOCATIONS: u32 = 256;
const MAX_WORKGROUPS_PER_DIM: u32 = 65_535;
const MAX_COMMAND_BUFFERS: usize = 64;
const MAX_COMMANDS_PER_ENCODER: usize = 4096;
const MAX_ERROR_SCOPES: usize = 32;
const MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// Per-page WebGPU binding state.
#[derive(Debug, Default)]
pub(super) struct WebGpuState {
    gpu_obj: RefCell<Option<(Value, HostRoot)>>,
}

// ---------------------------------------------------------------------------
// Internal Host State Types
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Eq, PartialEq)]
enum MapState {
    Unmapped,
    MappedRead,
    MappedWrite,
}

struct MappedRangeRecord {
    offset: usize,
    len: usize,
    array_buffer: ObjectId,
    root: HostRoot,
}

struct BufferRecord {
    size: u64,
    usage: u32,
    map_state: MapState,
    destroyed: bool,
    bytes: Vec<u8>,
    mapped_ranges: Vec<MappedRangeRecord>,
}

struct TextureRecord {
    width: u32,
    height: u32,
    depth_or_array_layers: u32,
    mip_level_count: u32,
    format: String,
    usage: u32,
    tracked_bytes: u64,
    destroyed: bool,
}

#[derive(Clone)]
struct ShaderRecord {
    entry_points: Vec<(String, u32)>,
}

struct ErrorScope {
    filter: String,
    captured: Option<String>,
}

struct DeviceInner {
    destroyed: bool,
    allocated_bytes: u64,
    next_id: u64,
    buffers: BTreeMap<u64, BufferRecord>,
    textures: BTreeMap<u64, TextureRecord>,
    shaders: BTreeMap<u64, ShaderRecord>,
    error_scopes: Vec<ErrorScope>,
}

impl DeviceInner {
    fn new() -> Self {
        Self {
            destroyed: false,
            allocated_bytes: 0,
            next_id: 1,
            buffers: BTreeMap::new(),
            textures: BTreeMap::new(),
            shaders: BTreeMap::new(),
            error_scopes: Vec::new(),
        }
    }

    fn alloc_id(&mut self) -> Option<u64> {
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1)?;
        Some(id)
    }

    fn record_error(&mut self, filter: &str, message: &str) {
        for scope in self.error_scopes.iter_mut().rev() {
            if scope.filter == filter {
                if scope.captured.is_none() {
                    scope.captured = Some(message.to_owned());
                }
                break;
            }
        }
    }
}

struct AdapterState;

struct DeviceState {
    inner: Rc<RefCell<DeviceInner>>,
    queue: RefCell<Option<(Value, HostRoot)>>,
}

struct QueueState {
    device: Rc<RefCell<DeviceInner>>,
}

struct BufferState {
    device: Rc<RefCell<DeviceInner>>,
    id: u64,
}

struct TextureState {
    device: Rc<RefCell<DeviceInner>>,
    id: u64,
}

struct ShaderModuleState {
    id: u64,
    label: String,
}

struct LabeledState {
    label: String,
}

#[derive(Clone)]
enum RecordedCmd {
    CopyBufferToBuffer {
        src: u64,
        src_offset: u64,
        dst: u64,
        dst_offset: u64,
        size: u64,
    },
    ClearBuffer {
        buffer: u64,
        offset: u64,
        size: u64,
    },
    ComputePass,
    RenderPass,
}

struct CommandEncoderState {
    device: Rc<RefCell<DeviceInner>>,
    commands: Rc<RefCell<Vec<RecordedCmd>>>,
    finished: RefCell<bool>,
}

struct ComputePassState {
    encoder_commands: Rc<RefCell<Vec<RecordedCmd>>>,
    has_pipeline: RefCell<bool>,
    ended: RefCell<bool>,
}

struct RenderPassState {
    encoder_commands: Rc<RefCell<Vec<RecordedCmd>>>,
    has_pipeline: RefCell<bool>,
    ended: RefCell<bool>,
}

struct CommandBufferState {
    label: String,
    commands: Vec<RecordedCmd>,
}

// ---------------------------------------------------------------------------
// Installation
// ---------------------------------------------------------------------------

/// Install WebGPU interfaces, global usage constants, and `navigator.gpu`.
pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        GPU,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "requestAdapter", gpu_request_adapter, 0)?;
            define_method(
                agent,
                proto,
                "getPreferredCanvasFormat",
                gpu_get_preferred_canvas_format,
                0,
            )
        },
    )?;

    install_interface(
        agent,
        GPU_ADAPTER_INFO,
        None,
        illegal_constructor,
        0,
        &[
            ("vendor", "get vendor", adapter_info_vendor),
            (
                "architecture",
                "get architecture",
                adapter_info_architecture,
            ),
            ("device", "get device", adapter_info_device),
            ("description", "get description", adapter_info_description),
        ],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        GPU_SUPPORTED_LIMITS,
        None,
        illegal_constructor,
        0,
        &[
            ("maxBufferSize", "get maxBufferSize", limit_max_buffer_size),
            (
                "maxTextureDimension2D",
                "get maxTextureDimension2D",
                limit_max_texture_dim_2d,
            ),
            (
                "maxTextureArrayLayers",
                "get maxTextureArrayLayers",
                limit_max_texture_layers,
            ),
            ("maxBindGroups", "get maxBindGroups", limit_max_bind_groups),
            (
                "maxBindingsPerBindGroup",
                "get maxBindingsPerBindGroup",
                limit_max_bindings_per_group,
            ),
            (
                "maxComputeWorkgroupSizeX",
                "get maxComputeWorkgroupSizeX",
                limit_max_wg_x,
            ),
            (
                "maxComputeWorkgroupSizeY",
                "get maxComputeWorkgroupSizeY",
                limit_max_wg_y,
            ),
            (
                "maxComputeWorkgroupSizeZ",
                "get maxComputeWorkgroupSizeZ",
                limit_max_wg_z,
            ),
            (
                "maxComputeInvocationsPerWorkgroup",
                "get maxComputeInvocationsPerWorkgroup",
                limit_max_wg_invocations,
            ),
            (
                "maxComputeWorkgroupsPerDimension",
                "get maxComputeWorkgroupsPerDimension",
                limit_max_wg_per_dim,
            ),
        ],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        GPU_ADAPTER,
        None,
        illegal_constructor,
        0,
        &[
            ("limits", "get limits", adapter_limits),
            ("info", "get info", adapter_info),
            (
                "isFallbackAdapter",
                "get isFallbackAdapter",
                adapter_is_fallback,
            ),
        ],
        |agent, proto| define_method(agent, proto, "requestDevice", adapter_request_device, 0),
    )?;

    install_interface(
        agent,
        GPU_DEVICE,
        None,
        illegal_constructor,
        0,
        &[
            ("limits", "get limits", device_limits),
            ("queue", "get queue", device_queue),
        ],
        |agent, proto| {
            define_method(agent, proto, "createBuffer", device_create_buffer, 1)?;
            define_method(agent, proto, "createTexture", device_create_texture, 1)?;
            define_method(
                agent,
                proto,
                "createShaderModule",
                device_create_shader_module,
                1,
            )?;
            define_method(
                agent,
                proto,
                "createBindGroupLayout",
                device_create_bind_group_layout,
                1,
            )?;
            define_method(agent, proto, "createBindGroup", device_create_bind_group, 1)?;
            define_method(
                agent,
                proto,
                "createComputePipeline",
                device_create_compute_pipeline,
                1,
            )?;
            define_method(
                agent,
                proto,
                "createRenderPipeline",
                device_create_render_pipeline,
                1,
            )?;
            define_method(
                agent,
                proto,
                "createCommandEncoder",
                device_create_command_encoder,
                0,
            )?;
            define_method(agent, proto, "pushErrorScope", device_push_error_scope, 1)?;
            define_method(agent, proto, "popErrorScope", device_pop_error_scope, 0)?;
            define_method(agent, proto, "destroy", device_destroy, 0)
        },
    )?;

    install_interface(
        agent,
        GPU_QUEUE,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "submit", queue_submit, 1)?;
            define_method(agent, proto, "writeBuffer", queue_write_buffer, 3)
        },
    )?;

    install_interface(
        agent,
        GPU_BUFFER,
        None,
        illegal_constructor,
        0,
        &[
            ("size", "get size", buffer_size),
            ("usage", "get usage", buffer_usage),
            ("mapState", "get mapState", buffer_map_state),
        ],
        |agent, proto| {
            define_method(agent, proto, "mapAsync", buffer_map_async, 1)?;
            define_method(agent, proto, "getMappedRange", buffer_get_mapped_range, 0)?;
            define_method(agent, proto, "unmap", buffer_unmap, 0)?;
            define_method(agent, proto, "destroy", buffer_destroy, 0)
        },
    )?;

    install_interface(
        agent,
        GPU_TEXTURE,
        None,
        illegal_constructor,
        0,
        &[
            ("width", "get width", texture_width),
            ("height", "get height", texture_height),
            (
                "depthOrArrayLayers",
                "get depthOrArrayLayers",
                texture_depth_or_layers,
            ),
            (
                "mipLevelCount",
                "get mipLevelCount",
                texture_mip_level_count,
            ),
            ("format", "get format", texture_format),
            ("usage", "get usage", texture_usage),
        ],
        |agent, proto| define_method(agent, proto, "destroy", texture_destroy, 0),
    )?;

    install_interface(
        agent,
        GPU_SHADER_MODULE,
        None,
        illegal_constructor,
        0,
        &[("label", "get label", shader_label)],
        |_, _| Ok(()),
    )?;

    for name in [
        GPU_BIND_GROUP_LAYOUT,
        GPU_BIND_GROUP,
        GPU_COMPUTE_PIPELINE,
        GPU_RENDER_PIPELINE,
    ] {
        install_interface(
            agent,
            name,
            None,
            illegal_constructor,
            0,
            &[("label", "get label", labeled_label)],
            |_, _| Ok(()),
        )?;
    }

    install_interface(
        agent,
        GPU_COMMAND_ENCODER,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(
                agent,
                proto,
                "copyBufferToBuffer",
                encoder_copy_buffer_to_buffer,
                5,
            )?;
            define_method(agent, proto, "clearBuffer", encoder_clear_buffer, 1)?;
            define_method(
                agent,
                proto,
                "beginComputePass",
                encoder_begin_compute_pass,
                0,
            )?;
            define_method(
                agent,
                proto,
                "beginRenderPass",
                encoder_begin_render_pass,
                1,
            )?;
            define_method(agent, proto, "finish", encoder_finish, 0)
        },
    )?;

    install_interface(
        agent,
        GPU_COMPUTE_PASS_ENCODER,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "setPipeline", compute_pass_set_pipeline, 1)?;
            define_method(agent, proto, "setBindGroup", compute_pass_set_bind_group, 2)?;
            define_method(
                agent,
                proto,
                "dispatchWorkgroups",
                compute_pass_dispatch_workgroups,
                1,
            )?;
            define_method(agent, proto, "end", compute_pass_end, 0)
        },
    )?;

    install_interface(
        agent,
        GPU_RENDER_PASS_ENCODER,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "setPipeline", render_pass_set_pipeline, 1)?;
            define_method(agent, proto, "setBindGroup", render_pass_set_bind_group, 2)?;
            define_method(
                agent,
                proto,
                "setVertexBuffer",
                render_pass_set_vertex_buffer,
                2,
            )?;
            define_method(agent, proto, "draw", render_pass_draw, 1)?;
            define_method(agent, proto, "end", render_pass_end, 0)
        },
    )?;

    install_interface(
        agent,
        GPU_COMMAND_BUFFER,
        None,
        illegal_constructor,
        0,
        &[("label", "get label", cmd_buffer_label)],
        |_, _| Ok(()),
    )?;

    // Global constant namespaces.
    install_const_namespace(
        agent,
        "GPUBufferUsage",
        &[
            ("MAP_READ", BUF_MAP_READ),
            ("MAP_WRITE", BUF_MAP_WRITE),
            ("COPY_SRC", BUF_COPY_SRC),
            ("COPY_DST", BUF_COPY_DST),
            ("INDEX", BUF_INDEX),
            ("VERTEX", BUF_VERTEX),
            ("UNIFORM", BUF_UNIFORM),
            ("STORAGE", BUF_STORAGE),
            ("INDIRECT", BUF_INDIRECT),
            ("QUERY_RESOLVE", BUF_QUERY_RESOLVE),
        ],
    )?;
    install_const_namespace(
        agent,
        "GPUTextureUsage",
        &[
            ("COPY_SRC", TEX_COPY_SRC),
            ("COPY_DST", TEX_COPY_DST),
            ("TEXTURE_BINDING", TEX_TEXTURE_BINDING),
            ("STORAGE_BINDING", TEX_STORAGE_BINDING),
            ("RENDER_ATTACHMENT", TEX_RENDER_ATTACHMENT),
        ],
    )?;
    install_const_namespace(
        agent,
        "GPUShaderStage",
        &[
            ("VERTEX", STAGE_VERTEX),
            ("FRAGMENT", STAGE_FRAGMENT),
            ("COMPUTE", STAGE_COMPUTE),
        ],
    )?;
    install_const_namespace(
        agent,
        "GPUMapMode",
        &[("READ", MAP_READ), ("WRITE", MAP_WRITE)],
    )?;

    // Wire `navigator.gpu` onto `Navigator.prototype`.
    if let Some(nav_proto) = agent.host_interface_prototype("Navigator") {
        let get = Value::object(agent.new_native_function(navigator_gpu_getter, "get gpu", 0)?);
        let key = agent.heap.key("gpu")?;
        agent.define_property_or_throw(
            nav_proto,
            key,
            PropertyDescriptor::accessor(get, Value::UNDEFINED, true, true),
        )?;
    }

    Ok(())
}

fn install_const_namespace(agent: &mut Agent, name: &str, entries: &[(&str, u32)]) -> JsResult<()> {
    let obj = agent.new_object()?;
    for &(field, val) in entries {
        let key = agent.heap.key(field)?;
        agent.define_property_or_throw(
            obj,
            key,
            PropertyDescriptor::data_with(Value::number(f64::from(val)), false, true, false),
        )?;
    }
    let global = agent.intrinsics.global;
    let key = agent.heap.key(name)?;
    agent.define_property_or_throw(
        global,
        key,
        PropertyDescriptor::data_with(Value::object(obj), true, false, true),
    )
}

fn navigator_gpu_getter(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |agent, page| {
        if super::privacy::should_gate_secure_context_member(page) {
            return Ok(Value::UNDEFINED);
        }
        if let Some((obj, _)) = page.webgpu.gpu_obj.borrow().as_ref() {
            return Ok(*obj);
        }
        let proto = prototype(agent, GPU)?;
        let obj = Value::object(agent.new_object_with(Some(proto))?);
        let root = agent.root(obj)?;
        *page.webgpu.gpu_obj.borrow_mut() = Some((obj, root));
        Ok(obj)
    })
}

// ---------------------------------------------------------------------------
// GPU & GPUAdapter
// ---------------------------------------------------------------------------

fn gpu_request_adapter(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let proto = prototype(agent, GPU_ADAPTER)?;
    let obj = agent.new_host_state(GPU_ADAPTER, proto, AdapterState, 0)?;
    resolved_promise(agent, Value::object(obj))
}

fn gpu_get_preferred_canvas_format(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::string(agent.heap.intern_str("bgra8unorm")?))
}

fn adapter_limits(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let proto = prototype(agent, GPU_SUPPORTED_LIMITS)?;
    Ok(Value::object(agent.new_object_with(Some(proto))?))
}

fn adapter_info(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let proto = prototype(agent, GPU_ADAPTER_INFO)?;
    Ok(Value::object(agent.new_object_with(Some(proto))?))
}

fn adapter_is_fallback(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(false))
}

fn adapter_info_vendor(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::string(agent.heap.intern_str("rustic")?))
}

fn adapter_info_architecture(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::string(agent.heap.intern_str("sandboxed-gpu")?))
}

fn adapter_info_device(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::string(agent.heap.intern_str("rustic-webgpu")?))
}

fn adapter_info_description(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::string(
        agent.heap.intern_str("Rustic Sandboxed WebGPU Adapter")?,
    ))
}

fn limit_max_buffer_size(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(MAX_BUFFER_SIZE as f64))
}
fn limit_max_texture_dim_2d(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(MAX_TEXTURE_DIM_2D)))
}
fn limit_max_texture_layers(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(MAX_TEXTURE_LAYERS)))
}
fn limit_max_bind_groups(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(MAX_BIND_GROUPS)))
}
fn limit_max_bindings_per_group(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(MAX_BINDINGS_PER_GROUP)))
}
fn limit_max_wg_x(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(MAX_WORKGROUP_X)))
}
fn limit_max_wg_y(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(MAX_WORKGROUP_Y)))
}
fn limit_max_wg_z(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(MAX_WORKGROUP_Z)))
}
fn limit_max_wg_invocations(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(MAX_WORKGROUP_INVOCATIONS)))
}
fn limit_max_wg_per_dim(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(MAX_WORKGROUPS_PER_DIM)))
}

fn adapter_request_device(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a GPUAdapter receiver");
    };
    if agent.host_state::<AdapterState>(obj, GPU_ADAPTER).is_none() {
        return agent.type_error("expected a GPUAdapter receiver");
    }
    let proto = prototype(agent, GPU_DEVICE)?;
    let state = DeviceState {
        inner: Rc::new(RefCell::new(DeviceInner::new())),
        queue: RefCell::new(None),
    };
    let dev = agent.new_host_state(GPU_DEVICE, proto, state, 0)?;
    resolved_promise(agent, Value::object(dev))
}

// ---------------------------------------------------------------------------
// GPUDevice
// ---------------------------------------------------------------------------

fn device_state(agent: &mut Agent, this: Value) -> JsResult<Rc<DeviceState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a GPUDevice receiver");
    };
    match agent.host_state::<DeviceState>(obj, GPU_DEVICE) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a GPUDevice receiver"),
    }
}

fn device_limits(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    device_state(agent, this)?;
    let proto = prototype(agent, GPU_SUPPORTED_LIMITS)?;
    Ok(Value::object(agent.new_object_with(Some(proto))?))
}

fn device_queue(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = device_state(agent, this)?;
    if let Some((val, _)) = state.queue.borrow().as_ref() {
        return Ok(*val);
    }
    let proto = prototype(agent, GPU_QUEUE)?;
    let obj = agent.new_host_state(
        GPU_QUEUE,
        proto,
        QueueState {
            device: Rc::clone(&state.inner),
        },
        0,
    )?;
    let val = Value::object(obj);
    let root = agent.root(val)?;
    *state.queue.borrow_mut() = Some((val, root));
    Ok(val)
}

fn device_create_buffer(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = device_state(agent, this)?;
    let desc_val = required_arg(agent, args, 0)?;
    let Some(desc) = desc_val.as_object() else {
        return agent.type_error("GPUBufferDescriptor must be an object");
    };
    let size = read_required_u64(agent, desc, "size")?;
    let usage = read_required_u32(agent, desc, "usage")?;
    let mapped_at_creation = read_optional_bool(agent, desc, "mappedAtCreation")?;

    let mut inner = state.inner.borrow_mut();
    if inner.destroyed {
        return throw_dom(agent, "OperationError", "GPUDevice has been destroyed");
    }
    if usage == 0 || (usage & !BUF_ALL) != 0 {
        inner.record_error("validation", "invalid GPUBufferUsage flags");
        return agent.type_error("invalid GPUBufferUsage flags");
    }
    if (usage & BUF_MAP_READ) != 0 && (usage & !(BUF_MAP_READ | BUF_COPY_DST)) != 0 {
        inner.record_error("validation", "MAP_READ can only be combined with COPY_DST");
        return agent.type_error("MAP_READ can only be combined with COPY_DST");
    }
    if (usage & BUF_MAP_WRITE) != 0 && (usage & !(BUF_MAP_WRITE | BUF_COPY_SRC)) != 0 {
        inner.record_error("validation", "MAP_WRITE can only be combined with COPY_SRC");
        return agent.type_error("MAP_WRITE can only be combined with COPY_SRC");
    }
    if size > MAX_BUFFER_SIZE {
        inner.record_error("validation", "buffer size exceeds maxBufferSize");
        return range_error(agent, "buffer size exceeds maxBufferSize");
    }
    if mapped_at_creation && size % 4 != 0 {
        inner.record_error(
            "validation",
            "mappedAtCreation buffer size must be a multiple of 4",
        );
        return range_error(
            agent,
            "mappedAtCreation buffer size must be a multiple of 4",
        );
    }
    let Some(next_total) = inner.allocated_bytes.checked_add(size) else {
        inner.record_error("out-of-memory", "buffer allocation overflow");
        return throw_dom(agent, "QuotaExceededError", "GPU memory budget exceeded");
    };
    if next_total > MAX_TOTAL_BYTES {
        inner.record_error("out-of-memory", "GPU device memory budget exceeded");
        return throw_dom(agent, "QuotaExceededError", "GPU memory budget exceeded");
    }
    let Ok(len) = usize::try_from(size) else {
        return throw_dom(
            agent,
            "QuotaExceededError",
            "buffer size exceeds host limit",
        );
    };
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(len).is_err() {
        inner.record_error("out-of-memory", "host memory exhausted");
        return throw_dom(agent, "QuotaExceededError", "host memory exhausted");
    }
    bytes.resize(len, 0);
    let Some(id) = inner.alloc_id() else {
        return throw_dom(agent, "OperationError", "GPU resource ID space exhausted");
    };
    inner.allocated_bytes = next_total;
    inner.buffers.insert(
        id,
        BufferRecord {
            size,
            usage,
            map_state: if mapped_at_creation {
                MapState::MappedWrite
            } else {
                MapState::Unmapped
            },
            destroyed: false,
            bytes,
            mapped_ranges: Vec::new(),
        },
    );
    drop(inner);

    let proto = prototype(agent, GPU_BUFFER)?;
    let obj = agent.new_host_state(
        GPU_BUFFER,
        proto,
        BufferState {
            device: Rc::clone(&state.inner),
            id,
        },
        0,
    )?;
    Ok(Value::object(obj))
}

fn device_create_texture(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = device_state(agent, this)?;
    let desc_val = required_arg(agent, args, 0)?;
    let Some(desc) = desc_val.as_object() else {
        return agent.type_error("GPUTextureDescriptor must be an object");
    };
    let (width, height, depth) = read_extent_3d(agent, desc)?;
    let format = read_required_string(agent, desc, "format")?;
    let usage = read_required_u32(agent, desc, "usage")?;
    let mip_level_count = read_optional_u32(agent, desc, "mipLevelCount")?.unwrap_or(1);

    let mut inner = state.inner.borrow_mut();
    if inner.destroyed {
        return throw_dom(agent, "OperationError", "GPUDevice has been destroyed");
    }
    if usage == 0 || (usage & !TEX_ALL) != 0 {
        inner.record_error("validation", "invalid GPUTextureUsage flags");
        return agent.type_error("invalid GPUTextureUsage flags");
    }
    if width == 0 || height == 0 || depth == 0 {
        inner.record_error("validation", "texture dimensions must be at least 1");
        return range_error(agent, "texture dimensions must be at least 1");
    }
    if width > MAX_TEXTURE_DIM_2D || height > MAX_TEXTURE_DIM_2D || depth > MAX_TEXTURE_LAYERS {
        inner.record_error("validation", "texture dimensions exceed device limits");
        return range_error(agent, "texture dimensions exceed device limits");
    }
    let bpp: u64 = match format.as_str() {
        "rgba8unorm" | "rgba8unorm-srgb" | "bgra8unorm" | "bgra8unorm-srgb" | "r32float"
        | "depth24plus" | "depth32float" => 4,
        "rgba32float" => 16,
        _ => {
            inner.record_error("validation", "unsupported GPUTextureFormat");
            return agent.type_error("unsupported GPUTextureFormat");
        }
    };
    let Some(tracked_bytes) = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|v| v.checked_mul(u64::from(depth)))
        .and_then(|v| v.checked_mul(bpp))
    else {
        return throw_dom(agent, "QuotaExceededError", "texture byte size overflow");
    };
    let Some(next_total) = inner.allocated_bytes.checked_add(tracked_bytes) else {
        return throw_dom(agent, "QuotaExceededError", "GPU memory budget exceeded");
    };
    if next_total > MAX_TOTAL_BYTES {
        inner.record_error("out-of-memory", "GPU device memory budget exceeded");
        return throw_dom(agent, "QuotaExceededError", "GPU memory budget exceeded");
    }
    let Some(id) = inner.alloc_id() else {
        return throw_dom(agent, "OperationError", "GPU resource ID space exhausted");
    };
    inner.allocated_bytes = next_total;
    inner.textures.insert(
        id,
        TextureRecord {
            width,
            height,
            depth_or_array_layers: depth,
            mip_level_count,
            format,
            usage,
            tracked_bytes,
            destroyed: false,
        },
    );
    drop(inner);

    let proto = prototype(agent, GPU_TEXTURE)?;
    let obj = agent.new_host_state(
        GPU_TEXTURE,
        proto,
        TextureState {
            device: Rc::clone(&state.inner),
            id,
        },
        0,
    )?;
    Ok(Value::object(obj))
}

fn device_create_shader_module(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = device_state(agent, this)?;
    let desc_val = required_arg(agent, args, 0)?;
    let Some(desc) = desc_val.as_object() else {
        return agent.type_error("GPUShaderModuleDescriptor must be an object");
    };
    let code = read_required_string(agent, desc, "code")?;
    let label = read_optional_string(agent, desc, "label")?.unwrap_or_default();

    let mut inner = state.inner.borrow_mut();
    if inner.destroyed {
        return throw_dom(agent, "OperationError", "GPUDevice has been destroyed");
    }
    let entry_points = match validate_wgsl_source(&code) {
        Ok(eps) => eps,
        Err(msg) => {
            inner.record_error("validation", &msg);
            return throw_dom(agent, "OperationError", &msg);
        }
    };
    let Some(id) = inner.alloc_id() else {
        return throw_dom(agent, "OperationError", "GPU resource ID space exhausted");
    };
    inner.shaders.insert(id, ShaderRecord { entry_points });
    drop(inner);

    let proto = prototype(agent, GPU_SHADER_MODULE)?;
    let obj = agent.new_host_state(GPU_SHADER_MODULE, proto, ShaderModuleState { id, label }, 0)?;
    Ok(Value::object(obj))
}

fn device_create_bind_group_layout(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    let state = device_state(agent, this)?;
    let desc_val = required_arg(agent, args, 0)?;
    let Some(desc) = desc_val.as_object() else {
        return agent.type_error("GPUBindGroupLayoutDescriptor must be an object");
    };
    let label = read_optional_string(agent, desc, "label")?.unwrap_or_default();
    if state.inner.borrow().destroyed {
        return throw_dom(agent, "OperationError", "GPUDevice has been destroyed");
    }
    let proto = prototype(agent, GPU_BIND_GROUP_LAYOUT)?;
    let obj = agent.new_host_state(GPU_BIND_GROUP_LAYOUT, proto, LabeledState { label }, 0)?;
    Ok(Value::object(obj))
}

fn device_create_bind_group(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = device_state(agent, this)?;
    let desc_val = required_arg(agent, args, 0)?;
    let Some(desc) = desc_val.as_object() else {
        return agent.type_error("GPUBindGroupDescriptor must be an object");
    };
    let label = read_optional_string(agent, desc, "label")?.unwrap_or_default();
    if state.inner.borrow().destroyed {
        return throw_dom(agent, "OperationError", "GPUDevice has been destroyed");
    }
    let proto = prototype(agent, GPU_BIND_GROUP)?;
    let obj = agent.new_host_state(GPU_BIND_GROUP, proto, LabeledState { label }, 0)?;
    Ok(Value::object(obj))
}

fn device_create_compute_pipeline(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    let state = device_state(agent, this)?;
    let desc_val = required_arg(agent, args, 0)?;
    let Some(desc) = desc_val.as_object() else {
        return agent.type_error("GPUComputePipelineDescriptor must be an object");
    };
    let label = read_optional_string(agent, desc, "label")?.unwrap_or_default();
    let comp_k = agent.heap.key("compute")?;
    let comp_v = agent.get(desc, comp_k)?;
    let Some(comp_obj) = comp_v.as_object() else {
        return agent.type_error("GPUComputePipelineDescriptor.compute must be an object");
    };
    let mod_k = agent.heap.key("module")?;
    let mod_v = agent.get(comp_obj, mod_k)?;
    let Some(mod_obj) = mod_v.as_object() else {
        return agent.type_error("compute.module must be a GPUShaderModule");
    };
    let Some(shader_state) = agent.host_state::<ShaderModuleState>(mod_obj, GPU_SHADER_MODULE)
    else {
        return agent.type_error("compute.module must be a GPUShaderModule");
    };
    let entry_point = read_optional_string(agent, comp_obj, "entryPoint")?;

    let mut inner = state.inner.borrow_mut();
    if inner.destroyed {
        return throw_dom(agent, "OperationError", "GPUDevice has been destroyed");
    }
    let valid_ep =
        inner
            .shaders
            .get(&shader_state.id)
            .is_some_and(|shader| match entry_point.as_deref() {
                Some(name) => shader
                    .entry_points
                    .iter()
                    .any(|(ep, st)| ep == name && *st == STAGE_COMPUTE),
                None => shader
                    .entry_points
                    .iter()
                    .any(|(_, st)| *st == STAGE_COMPUTE),
            });
    if !valid_ep {
        inner.record_error(
            "validation",
            "compute entryPoint not found in shader module",
        );
        return throw_dom(
            agent,
            "OperationError",
            "compute entryPoint not found in shader module",
        );
    }
    drop(inner);

    let proto = prototype(agent, GPU_COMPUTE_PIPELINE)?;
    let obj = agent.new_host_state(GPU_COMPUTE_PIPELINE, proto, LabeledState { label }, 0)?;
    Ok(Value::object(obj))
}

fn device_create_render_pipeline(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    let state = device_state(agent, this)?;
    let desc_val = required_arg(agent, args, 0)?;
    let Some(desc) = desc_val.as_object() else {
        return agent.type_error("GPURenderPipelineDescriptor must be an object");
    };
    let label = read_optional_string(agent, desc, "label")?.unwrap_or_default();
    let vert_k = agent.heap.key("vertex")?;
    let vert_v = agent.get(desc, vert_k)?;
    let Some(vert_obj) = vert_v.as_object() else {
        return agent.type_error("GPURenderPipelineDescriptor.vertex must be an object");
    };
    let mod_k = agent.heap.key("module")?;
    let mod_v = agent.get(vert_obj, mod_k)?;
    let Some(mod_obj) = mod_v.as_object() else {
        return agent.type_error("vertex.module must be a GPUShaderModule");
    };
    let Some(shader_state) = agent.host_state::<ShaderModuleState>(mod_obj, GPU_SHADER_MODULE)
    else {
        return agent.type_error("vertex.module must be a GPUShaderModule");
    };
    let entry_point = read_optional_string(agent, vert_obj, "entryPoint")?;

    let mut inner = state.inner.borrow_mut();
    if inner.destroyed {
        return throw_dom(agent, "OperationError", "GPUDevice has been destroyed");
    }
    let valid_ep =
        inner
            .shaders
            .get(&shader_state.id)
            .is_some_and(|shader| match entry_point.as_deref() {
                Some(name) => shader
                    .entry_points
                    .iter()
                    .any(|(ep, st)| ep == name && *st == STAGE_VERTEX),
                None => shader
                    .entry_points
                    .iter()
                    .any(|(_, st)| *st == STAGE_VERTEX),
            });
    if !valid_ep {
        inner.record_error("validation", "vertex entryPoint not found in shader module");
        return throw_dom(
            agent,
            "OperationError",
            "vertex entryPoint not found in shader module",
        );
    }
    drop(inner);

    let proto = prototype(agent, GPU_RENDER_PIPELINE)?;
    let obj = agent.new_host_state(GPU_RENDER_PIPELINE, proto, LabeledState { label }, 0)?;
    Ok(Value::object(obj))
}

fn device_create_command_encoder(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = device_state(agent, this)?;
    if state.inner.borrow().destroyed {
        return throw_dom(agent, "OperationError", "GPUDevice has been destroyed");
    }
    let proto = prototype(agent, GPU_COMMAND_ENCODER)?;
    let obj = agent.new_host_state(
        GPU_COMMAND_ENCODER,
        proto,
        CommandEncoderState {
            device: Rc::clone(&state.inner),
            commands: Rc::new(RefCell::new(Vec::new())),
            finished: RefCell::new(false),
        },
        0,
    )?;
    Ok(Value::object(obj))
}

fn device_push_error_scope(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = device_state(agent, this)?;
    let arg0 = required_arg(agent, args, 0)?;
    let filter = to_lossy(agent, arg0)?;
    if !matches!(filter.as_str(), "validation" | "out-of-memory" | "internal") {
        return agent.type_error("invalid GPUErrorFilter");
    }
    let mut inner = state.inner.borrow_mut();
    if inner.error_scopes.len() >= MAX_ERROR_SCOPES {
        return throw_dom(agent, "OperationError", "error scope depth limit exceeded");
    }
    inner.error_scopes.push(ErrorScope {
        filter,
        captured: None,
    });
    Ok(Value::UNDEFINED)
}

fn device_pop_error_scope(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = device_state(agent, this)?;
    let scope = state.inner.borrow_mut().error_scopes.pop();
    let Some(scope) = scope else {
        let err = dom_exception::new(
            agent,
            "OperationError",
            "popErrorScope called with no active error scope",
        )?;
        return rejected_promise(agent, err);
    };
    let val = match scope.captured {
        None => Value::NULL,
        Some(msg) => {
            let obj = agent.new_object()?;
            let k = agent.heap.key("message")?;
            let s = Value::string(agent.heap.intern_str(&msg)?);
            agent.define_property_or_throw(
                obj,
                k,
                PropertyDescriptor::data_with(s, true, true, true),
            )?;
            Value::object(obj)
        }
    };
    resolved_promise(agent, val)
}

fn device_destroy(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = device_state(agent, this)?;
    state.inner.borrow_mut().destroyed = true;
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// GPUBuffer
// ---------------------------------------------------------------------------

fn buffer_state(agent: &mut Agent, this: Value) -> JsResult<Rc<BufferState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a GPUBuffer receiver");
    };
    match agent.host_state::<BufferState>(obj, GPU_BUFFER) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a GPUBuffer receiver"),
    }
}

fn buffer_size(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = buffer_state(agent, this)?;
    let inner = state.device.borrow();
    let size = inner.buffers.get(&state.id).map_or(0, |b| b.size);
    Ok(Value::number(size as f64))
}

fn buffer_usage(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = buffer_state(agent, this)?;
    let inner = state.device.borrow();
    let usage = inner.buffers.get(&state.id).map_or(0, |b| b.usage);
    Ok(Value::number(f64::from(usage)))
}

fn buffer_map_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = buffer_state(agent, this)?;
    let inner = state.device.borrow();
    let label = match inner.buffers.get(&state.id).map(|b| b.map_state) {
        Some(MapState::MappedRead | MapState::MappedWrite) => "mapped",
        _ => "unmapped",
    };
    Ok(Value::string(agent.heap.intern_str(label)?))
}

fn buffer_map_async(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = match buffer_state(agent, this) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let mode_val = match required_arg(agent, args, 0) {
        Ok(v) => v,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let mode = match to_non_neg_u32(agent, mode_val, "mode") {
        Ok(m) => m,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };

    let mut inner = state.device.borrow_mut();
    let err_msg: Option<&'static str> = if inner.destroyed {
        Some("GPUDevice has been destroyed")
    } else if let Some(buf) = inner.buffers.get_mut(&state.id) {
        if buf.destroyed {
            Some("cannot map a destroyed GPUBuffer")
        } else if buf.map_state != MapState::Unmapped {
            Some("GPUBuffer is already mapped")
        } else if mode == MAP_READ && (buf.usage & BUF_MAP_READ) != 0 {
            buf.map_state = MapState::MappedRead;
            None
        } else if mode == MAP_WRITE && (buf.usage & BUF_MAP_WRITE) != 0 {
            buf.map_state = MapState::MappedWrite;
            None
        } else {
            Some("GPUBuffer lacks required MAP_READ/MAP_WRITE usage")
        }
    } else {
        Some("unknown GPUBuffer")
    };
    drop(inner);

    if let Some(msg) = err_msg {
        let err = dom_exception::new(agent, "OperationError", msg)?;
        return rejected_promise(agent, err);
    }
    resolved_promise(agent, Value::UNDEFINED)
}

fn buffer_get_mapped_range(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = buffer_state(agent, this)?;
    let offset = match args.first().copied() {
        Some(v) if v != Value::UNDEFINED => to_non_neg_u64(agent, v, "offset")?,
        _ => 0,
    };
    let req_size = match args.get(1).copied() {
        Some(v) if v != Value::UNDEFINED => Some(to_non_neg_u64(agent, v, "size")?),
        _ => None,
    };

    let (slice_bytes, start_idx, len_idx, is_write) = {
        let inner = state.device.borrow();
        let Some(buf) = inner.buffers.get(&state.id) else {
            return throw_dom(agent, "OperationError", "unknown GPUBuffer");
        };
        if buf.destroyed || buf.map_state == MapState::Unmapped {
            return throw_dom(agent, "OperationError", "GPUBuffer is not mapped");
        }
        if offset % 8 != 0 {
            return range_error(agent, "getMappedRange offset must be 8-byte aligned");
        }
        let len = match req_size {
            Some(s) => s,
            None => match buf.size.checked_sub(offset) {
                Some(rem) => rem,
                None => return range_error(agent, "getMappedRange offset out of bounds"),
            },
        };
        if len % 4 != 0 {
            return range_error(agent, "getMappedRange size must be 4-byte aligned");
        }
        let Some(end) = offset.checked_add(len) else {
            return range_error(agent, "getMappedRange overflow");
        };
        if end > buf.size {
            return range_error(agent, "getMappedRange exceeds buffer size");
        }
        let start = offset as usize;
        let end_usize = end as usize;
        (
            buf.bytes[start..end_usize].to_vec(),
            start,
            end_usize - start,
            buf.map_state == MapState::MappedWrite,
        )
    };

    let owner = this.as_object().expect("GPUBuffer receiver");
    let ab_val = agent.new_web_array_buffer(owner, &slice_bytes)?;
    if is_write {
        if let Some(ab_obj) = ab_val.as_object() {
            let root = agent.root(ab_val)?;
            if let Some(buf) = state.device.borrow_mut().buffers.get_mut(&state.id) {
                buf.mapped_ranges.push(MappedRangeRecord {
                    offset: start_idx,
                    len: len_idx,
                    array_buffer: ab_obj,
                    root,
                });
            }
        }
    }
    Ok(ab_val)
}

fn buffer_unmap(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = buffer_state(agent, this)?;
    let ranges: Vec<MappedRangeRecord> = {
        let mut inner = state.device.borrow_mut();
        if let Some(buf) = inner.buffers.get_mut(&state.id) {
            buf.map_state = MapState::Unmapped;
            std::mem::take(&mut buf.mapped_ranges)
        } else {
            Vec::new()
        }
    };
    for rec in ranges {
        if let Some(data) = agent.array_buffer_bytes(rec.array_buffer) {
            let mut inner = state.device.borrow_mut();
            if let Some(buf) = inner.buffers.get_mut(&state.id) {
                let end = rec.offset.saturating_add(rec.len);
                if !buf.destroyed && end <= buf.bytes.len() && data.len() == rec.len {
                    buf.bytes[rec.offset..end].copy_from_slice(&data);
                }
            }
        }
        agent.unroot(rec.root);
    }
    Ok(Value::UNDEFINED)
}

fn buffer_destroy(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = buffer_state(agent, this)?;
    let ranges: Vec<MappedRangeRecord> = {
        let mut inner = state.device.borrow_mut();
        let mut reclaimed = 0u64;
        let mut out = Vec::new();
        if let Some(buf) = inner.buffers.get_mut(&state.id) {
            if !buf.destroyed {
                reclaimed = buf.size;
                buf.destroyed = true;
                buf.map_state = MapState::Unmapped;
                buf.bytes.clear();
                out = std::mem::take(&mut buf.mapped_ranges);
            }
        }
        inner.allocated_bytes = inner.allocated_bytes.saturating_sub(reclaimed);
        out
    };
    for rec in ranges {
        agent.unroot(rec.root);
    }
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// GPUTexture & Labeled Resources
// ---------------------------------------------------------------------------

fn texture_state(agent: &mut Agent, this: Value) -> JsResult<Rc<TextureState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a GPUTexture receiver");
    };
    match agent.host_state::<TextureState>(obj, GPU_TEXTURE) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a GPUTexture receiver"),
    }
}

fn texture_width(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = texture_state(agent, this)?;
    let v = state
        .device
        .borrow()
        .textures
        .get(&state.id)
        .map_or(0, |t| t.width);
    Ok(Value::number(f64::from(v)))
}

fn texture_height(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = texture_state(agent, this)?;
    let v = state
        .device
        .borrow()
        .textures
        .get(&state.id)
        .map_or(0, |t| t.height);
    Ok(Value::number(f64::from(v)))
}

fn texture_depth_or_layers(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = texture_state(agent, this)?;
    let v = state
        .device
        .borrow()
        .textures
        .get(&state.id)
        .map_or(0, |t| t.depth_or_array_layers);
    Ok(Value::number(f64::from(v)))
}

fn texture_mip_level_count(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = texture_state(agent, this)?;
    let v = state
        .device
        .borrow()
        .textures
        .get(&state.id)
        .map_or(0, |t| t.mip_level_count);
    Ok(Value::number(f64::from(v)))
}

fn texture_format(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = texture_state(agent, this)?;
    let fmt = state
        .device
        .borrow()
        .textures
        .get(&state.id)
        .map(|t| t.format.clone())
        .unwrap_or_default();
    Ok(Value::string(agent.heap.intern_str(&fmt)?))
}

fn texture_usage(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = texture_state(agent, this)?;
    let v = state
        .device
        .borrow()
        .textures
        .get(&state.id)
        .map_or(0, |t| t.usage);
    Ok(Value::number(f64::from(v)))
}

fn texture_destroy(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = texture_state(agent, this)?;
    let mut inner = state.device.borrow_mut();
    let mut reclaimed = 0u64;
    if let Some(tex) = inner.textures.get_mut(&state.id) {
        if !tex.destroyed {
            reclaimed = tex.tracked_bytes;
            tex.destroyed = true;
        }
    }
    inner.allocated_bytes = inner.allocated_bytes.saturating_sub(reclaimed);
    Ok(Value::UNDEFINED)
}

fn shader_label(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a GPUShaderModule receiver");
    };
    let Some(state) = agent.host_state::<ShaderModuleState>(obj, GPU_SHADER_MODULE) else {
        return agent.type_error("expected a GPUShaderModule receiver");
    };
    Ok(Value::string(agent.heap.intern_str(&state.label)?))
}

fn labeled_label(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a WebGPU object receiver");
    };
    for iface in [
        GPU_BIND_GROUP_LAYOUT,
        GPU_BIND_GROUP,
        GPU_COMPUTE_PIPELINE,
        GPU_RENDER_PIPELINE,
    ] {
        if let Some(state) = agent.host_state::<LabeledState>(obj, iface) {
            return Ok(Value::string(agent.heap.intern_str(&state.label)?));
        }
    }
    agent.type_error("expected a WebGPU object receiver")
}

// ---------------------------------------------------------------------------
// Command Encoder, Passes & Queue
// ---------------------------------------------------------------------------

fn encoder_state(agent: &mut Agent, this: Value) -> JsResult<Rc<CommandEncoderState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a GPUCommandEncoder receiver");
    };
    match agent.host_state::<CommandEncoderState>(obj, GPU_COMMAND_ENCODER) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a GPUCommandEncoder receiver"),
    }
}

fn encoder_copy_buffer_to_buffer(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    let state = encoder_state(agent, this)?;
    if *state.finished.borrow() {
        return throw_dom(agent, "InvalidStateError", "command encoder is finished");
    }
    let a0 = required_arg(agent, args, 0)?;
    let src = buffer_state(agent, a0)?;
    let a1 = required_arg(agent, args, 1)?;
    let src_offset = to_non_neg_u64(agent, a1, "sourceOffset")?;
    let a2 = required_arg(agent, args, 2)?;
    let dst = buffer_state(agent, a2)?;
    let a3 = required_arg(agent, args, 3)?;
    let dst_offset = to_non_neg_u64(agent, a3, "destinationOffset")?;
    let a4 = required_arg(agent, args, 4)?;
    let size = to_non_neg_u64(agent, a4, "size")?;
    if src.id == dst.id {
        return agent.type_error("copyBufferToBuffer source and destination must differ");
    }
    if src_offset % 4 != 0 || dst_offset % 4 != 0 || size % 4 != 0 {
        return range_error(
            agent,
            "copyBufferToBuffer offsets and size must be 4-byte aligned",
        );
    }
    let mut cmds = state.commands.borrow_mut();
    if cmds.len() >= MAX_COMMANDS_PER_ENCODER {
        return throw_dom(
            agent,
            "OperationError",
            "command encoder command limit exceeded",
        );
    }
    cmds.push(RecordedCmd::CopyBufferToBuffer {
        src: src.id,
        src_offset,
        dst: dst.id,
        dst_offset,
        size,
    });
    Ok(Value::UNDEFINED)
}

fn encoder_clear_buffer(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = encoder_state(agent, this)?;
    if *state.finished.borrow() {
        return throw_dom(agent, "InvalidStateError", "command encoder is finished");
    }
    let a0 = required_arg(agent, args, 0)?;
    let buf = buffer_state(agent, a0)?;
    let offset = match args.get(1).copied() {
        Some(v) if v != Value::UNDEFINED => to_non_neg_u64(agent, v, "offset")?,
        _ => 0,
    };
    let buf_size = state
        .device
        .borrow()
        .buffers
        .get(&buf.id)
        .map_or(0, |b| b.size);
    let size = match args.get(2).copied() {
        Some(v) if v != Value::UNDEFINED => to_non_neg_u64(agent, v, "size")?,
        _ => buf_size.saturating_sub(offset),
    };
    if offset % 4 != 0 || size % 4 != 0 {
        return range_error(agent, "clearBuffer offset and size must be 4-byte aligned");
    }
    let mut cmds = state.commands.borrow_mut();
    if cmds.len() >= MAX_COMMANDS_PER_ENCODER {
        return throw_dom(
            agent,
            "OperationError",
            "command encoder command limit exceeded",
        );
    }
    cmds.push(RecordedCmd::ClearBuffer {
        buffer: buf.id,
        offset,
        size,
    });
    Ok(Value::UNDEFINED)
}

fn encoder_begin_compute_pass(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = encoder_state(agent, this)?;
    if *state.finished.borrow() {
        return throw_dom(agent, "InvalidStateError", "command encoder is finished");
    }
    let proto = prototype(agent, GPU_COMPUTE_PASS_ENCODER)?;
    let obj = agent.new_host_state(
        GPU_COMPUTE_PASS_ENCODER,
        proto,
        ComputePassState {
            encoder_commands: Rc::clone(&state.commands),
            has_pipeline: RefCell::new(false),
            ended: RefCell::new(false),
        },
        0,
    )?;
    Ok(Value::object(obj))
}

fn encoder_begin_render_pass(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = encoder_state(agent, this)?;
    if *state.finished.borrow() {
        return throw_dom(agent, "InvalidStateError", "command encoder is finished");
    }
    let desc_val = required_arg(agent, args, 0)?;
    if desc_val.as_object().is_none() {
        return agent.type_error("GPURenderPassDescriptor must be an object");
    }
    let proto = prototype(agent, GPU_RENDER_PASS_ENCODER)?;
    let obj = agent.new_host_state(
        GPU_RENDER_PASS_ENCODER,
        proto,
        RenderPassState {
            encoder_commands: Rc::clone(&state.commands),
            has_pipeline: RefCell::new(false),
            ended: RefCell::new(false),
        },
        0,
    )?;
    Ok(Value::object(obj))
}

fn encoder_finish(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = encoder_state(agent, this)?;
    if *state.finished.borrow() {
        return throw_dom(
            agent,
            "InvalidStateError",
            "command encoder has already been finished",
        );
    }
    let label = match args.first().copied().and_then(Value::as_object) {
        Some(obj) => read_optional_string(agent, obj, "label")?.unwrap_or_default(),
        None => String::new(),
    };
    *state.finished.borrow_mut() = true;
    let commands = std::mem::take(&mut *state.commands.borrow_mut());
    let proto = prototype(agent, GPU_COMMAND_BUFFER)?;
    let obj = agent.new_host_state(
        GPU_COMMAND_BUFFER,
        proto,
        CommandBufferState { label, commands },
        0,
    )?;
    Ok(Value::object(obj))
}

fn compute_pass_state(agent: &mut Agent, this: Value) -> JsResult<Rc<ComputePassState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a GPUComputePassEncoder receiver");
    };
    match agent.host_state::<ComputePassState>(obj, GPU_COMPUTE_PASS_ENCODER) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a GPUComputePassEncoder receiver"),
    }
}

fn compute_pass_set_pipeline(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = compute_pass_state(agent, this)?;
    if *state.ended.borrow() {
        return throw_dom(agent, "InvalidStateError", "compute pass has ended");
    }
    let pipe = required_arg(agent, args, 0)?;
    let Some(obj) = pipe.as_object() else {
        return agent.type_error("expected a GPUComputePipeline");
    };
    if agent
        .host_state::<LabeledState>(obj, GPU_COMPUTE_PIPELINE)
        .is_none()
    {
        return agent.type_error("expected a GPUComputePipeline");
    }
    *state.has_pipeline.borrow_mut() = true;
    Ok(Value::UNDEFINED)
}

fn compute_pass_set_bind_group(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = compute_pass_state(agent, this)?;
    if *state.ended.borrow() {
        return throw_dom(agent, "InvalidStateError", "compute pass has ended");
    }
    let a0 = required_arg(agent, args, 0)?;
    let idx = to_non_neg_u32(agent, a0, "index")?;
    if idx >= MAX_BIND_GROUPS {
        return range_error(agent, "bind group index exceeds maxBindGroups");
    }
    let _ = required_arg(agent, args, 1)?;
    Ok(Value::UNDEFINED)
}

fn compute_pass_dispatch_workgroups(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    let state = compute_pass_state(agent, this)?;
    if *state.ended.borrow() {
        return throw_dom(agent, "InvalidStateError", "compute pass has ended");
    }
    if !*state.has_pipeline.borrow() {
        return throw_dom(
            agent,
            "OperationError",
            "dispatchWorkgroups called without a bound pipeline",
        );
    }
    let a0 = required_arg(agent, args, 0)?;
    let x = to_non_neg_u32(agent, a0, "workgroupCountX")?;
    let y = match args.get(1).copied() {
        Some(v) if v != Value::UNDEFINED => to_non_neg_u32(agent, v, "workgroupCountY")?,
        _ => 1,
    };
    let z = match args.get(2).copied() {
        Some(v) if v != Value::UNDEFINED => to_non_neg_u32(agent, v, "workgroupCountZ")?,
        _ => 1,
    };
    if x > MAX_WORKGROUPS_PER_DIM || y > MAX_WORKGROUPS_PER_DIM || z > MAX_WORKGROUPS_PER_DIM {
        return range_error(
            agent,
            "dispatchWorkgroups exceeds maxComputeWorkgroupsPerDimension",
        );
    }
    Ok(Value::UNDEFINED)
}

fn compute_pass_end(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = compute_pass_state(agent, this)?;
    *state.ended.borrow_mut() = true;
    state
        .encoder_commands
        .borrow_mut()
        .push(RecordedCmd::ComputePass);
    Ok(Value::UNDEFINED)
}

fn render_pass_state(agent: &mut Agent, this: Value) -> JsResult<Rc<RenderPassState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a GPURenderPassEncoder receiver");
    };
    match agent.host_state::<RenderPassState>(obj, GPU_RENDER_PASS_ENCODER) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a GPURenderPassEncoder receiver"),
    }
}

fn render_pass_set_pipeline(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = render_pass_state(agent, this)?;
    if *state.ended.borrow() {
        return throw_dom(agent, "InvalidStateError", "render pass has ended");
    }
    let pipe = required_arg(agent, args, 0)?;
    let Some(obj) = pipe.as_object() else {
        return agent.type_error("expected a GPURenderPipeline");
    };
    if agent
        .host_state::<LabeledState>(obj, GPU_RENDER_PIPELINE)
        .is_none()
    {
        return agent.type_error("expected a GPURenderPipeline");
    }
    *state.has_pipeline.borrow_mut() = true;
    Ok(Value::UNDEFINED)
}

fn render_pass_set_bind_group(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = render_pass_state(agent, this)?;
    if *state.ended.borrow() {
        return throw_dom(agent, "InvalidStateError", "render pass has ended");
    }
    let a0 = required_arg(agent, args, 0)?;
    let idx = to_non_neg_u32(agent, a0, "index")?;
    if idx >= MAX_BIND_GROUPS {
        return range_error(agent, "bind group index exceeds maxBindGroups");
    }
    let _ = required_arg(agent, args, 1)?;
    Ok(Value::UNDEFINED)
}

fn render_pass_set_vertex_buffer(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    let state = render_pass_state(agent, this)?;
    if *state.ended.borrow() {
        return throw_dom(agent, "InvalidStateError", "render pass has ended");
    }
    let arg0 = required_arg(agent, args, 0)?;
    let _slot = to_non_neg_u32(agent, arg0, "slot")?;
    let arg1 = required_arg(agent, args, 1)?;
    let _buf = buffer_state(agent, arg1)?;
    Ok(Value::UNDEFINED)
}

fn render_pass_draw(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = render_pass_state(agent, this)?;
    if *state.ended.borrow() {
        return throw_dom(agent, "InvalidStateError", "render pass has ended");
    }
    if !*state.has_pipeline.borrow() {
        return throw_dom(
            agent,
            "OperationError",
            "draw called without a bound pipeline",
        );
    }
    let arg0 = required_arg(agent, args, 0)?;
    let _vertex_count = to_non_neg_u32(agent, arg0, "vertexCount")?;
    Ok(Value::UNDEFINED)
}

fn render_pass_end(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = render_pass_state(agent, this)?;
    *state.ended.borrow_mut() = true;
    state
        .encoder_commands
        .borrow_mut()
        .push(RecordedCmd::RenderPass);
    Ok(Value::UNDEFINED)
}

fn cmd_buffer_label(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a GPUCommandBuffer receiver");
    };
    let Some(state) = agent.host_state::<CommandBufferState>(obj, GPU_COMMAND_BUFFER) else {
        return agent.type_error("expected a GPUCommandBuffer receiver");
    };
    Ok(Value::string(agent.heap.intern_str(&state.label)?))
}

fn queue_state(agent: &mut Agent, this: Value) -> JsResult<Rc<QueueState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a GPUQueue receiver");
    };
    match agent.host_state::<QueueState>(obj, GPU_QUEUE) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a GPUQueue receiver"),
    }
}

fn queue_write_buffer(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = queue_state(agent, this)?;
    let a0 = required_arg(agent, args, 0)?;
    let buf = buffer_state(agent, a0)?;
    let a1 = required_arg(agent, args, 1)?;
    let offset = to_non_neg_u64(agent, a1, "bufferOffset")?;
    let data_val = required_arg(agent, args, 2)?;
    if !agent.is_web_buffer_source(data_val) {
        return agent.type_error("writeBuffer data must be an ArrayBuffer or TypedArray");
    }
    let src = agent.web_buffer_source(data_val)?;
    let raw = agent.web_buffer_bytes(src).to_vec();
    let data_offset = match args.get(3).copied() {
        Some(v) if v != Value::UNDEFINED => to_non_neg_u64(agent, v, "dataOffset")? as usize,
        _ => 0,
    };
    let copy_len = match args.get(4).copied() {
        Some(v) if v != Value::UNDEFINED => to_non_neg_u64(agent, v, "size")? as usize,
        _ => raw.len().saturating_sub(data_offset),
    };
    let Some(data_end) = data_offset.checked_add(copy_len) else {
        return range_error(agent, "writeBuffer dataOffset + size overflow");
    };
    if data_end > raw.len() {
        return range_error(agent, "writeBuffer data slice out of bounds");
    }
    let slice = &raw[data_offset..data_end];
    if offset % 4 != 0 || slice.len() % 4 != 0 {
        return range_error(agent, "writeBuffer offset and size must be 4-byte aligned");
    }

    let mut inner = state.device.borrow_mut();
    if inner.destroyed {
        return throw_dom(agent, "OperationError", "GPUDevice has been destroyed");
    }
    let Some(target) = inner.buffers.get_mut(&buf.id) else {
        return throw_dom(agent, "OperationError", "unknown GPUBuffer");
    };
    if target.destroyed || target.map_state != MapState::Unmapped {
        return throw_dom(
            agent,
            "InvalidStateError",
            "writeBuffer target is destroyed or mapped",
        );
    }
    if (target.usage & BUF_COPY_DST) == 0 {
        return throw_dom(agent, "OperationError", "writeBuffer target lacks COPY_DST");
    }
    let Some(end) = offset.checked_add(slice.len() as u64) else {
        return range_error(agent, "writeBuffer range overflow");
    };
    if end > target.size {
        return range_error(agent, "writeBuffer exceeds buffer size");
    }
    target.bytes[offset as usize..end as usize].copy_from_slice(slice);
    Ok(Value::UNDEFINED)
}

fn queue_submit(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = queue_state(agent, this)?;
    let list_val = required_arg(agent, args, 0)?;
    let Some(list_obj) = list_val.as_object() else {
        return agent.type_error("submit expects a sequence of GPUCommandBuffer");
    };
    let len_k = agent.heap.key("length")?;
    let len_v = agent.get(list_obj, len_k)?;
    let count = to_non_neg_u64(agent, len_v, "length")? as usize;
    if count > MAX_COMMAND_BUFFERS {
        return range_error(agent, "submit command buffer count exceeds limit");
    }

    let mut all_commands: Vec<RecordedCmd> = Vec::new();
    for i in 0..count {
        let idx_k = agent.heap.key(&i.to_string())?;
        let item = agent.get(list_obj, idx_k)?;
        let Some(item_obj) = item.as_object() else {
            return agent.type_error("submit element must be a GPUCommandBuffer");
        };
        let Some(cb) = agent.host_state::<CommandBufferState>(item_obj, GPU_COMMAND_BUFFER) else {
            return agent.type_error("submit element must be a GPUCommandBuffer");
        };
        all_commands.extend(cb.commands.iter().cloned());
    }

    let mut inner = state.device.borrow_mut();
    if inner.destroyed {
        return throw_dom(agent, "OperationError", "GPUDevice has been destroyed");
    }
    // Atomic phase 1: validate every command before mutating buffer bytes.
    for cmd in &all_commands {
        if let Err(msg) = validate_recorded_cmd(&inner, cmd) {
            inner.record_error("validation", msg);
            return throw_dom(agent, "OperationError", msg);
        }
    }
    // Phase 2: execute validated commands.
    for cmd in &all_commands {
        match cmd {
            RecordedCmd::CopyBufferToBuffer {
                src,
                src_offset,
                dst,
                dst_offset,
                size,
            } => {
                let s_start = *src_offset as usize;
                let s_end = (*src_offset + *size) as usize;
                let d_start = *dst_offset as usize;
                let d_end = (*dst_offset + *size) as usize;
                let bytes = inner.buffers[src].bytes[s_start..s_end].to_vec();
                if let Some(dest) = inner.buffers.get_mut(dst) {
                    dest.bytes[d_start..d_end].copy_from_slice(&bytes);
                }
            }
            RecordedCmd::ClearBuffer {
                buffer,
                offset,
                size,
            } => {
                let start = *offset as usize;
                let end = (*offset + *size) as usize;
                if let Some(buf) = inner.buffers.get_mut(buffer) {
                    buf.bytes[start..end].fill(0);
                }
            }
            RecordedCmd::ComputePass | RecordedCmd::RenderPass => {}
        }
    }
    Ok(Value::UNDEFINED)
}

fn validate_recorded_cmd(inner: &DeviceInner, cmd: &RecordedCmd) -> Result<(), &'static str> {
    match cmd {
        RecordedCmd::CopyBufferToBuffer {
            src,
            src_offset,
            dst,
            dst_offset,
            size,
        } => {
            let s = inner.buffers.get(src).ok_or("unknown copy source buffer")?;
            let d = inner
                .buffers
                .get(dst)
                .ok_or("unknown copy destination buffer")?;
            if s.destroyed || d.destroyed {
                return Err("copyBufferToBuffer references a destroyed buffer");
            }
            if s.map_state != MapState::Unmapped || d.map_state != MapState::Unmapped {
                return Err("copyBufferToBuffer requires unmapped buffers");
            }
            if (s.usage & BUF_COPY_SRC) == 0 {
                return Err("source buffer lacks COPY_SRC");
            }
            if (d.usage & BUF_COPY_DST) == 0 {
                return Err("destination buffer lacks COPY_DST");
            }
            let s_end = src_offset.checked_add(*size).ok_or("source overflow")?;
            let d_end = dst_offset
                .checked_add(*size)
                .ok_or("destination overflow")?;
            if s_end > s.size || d_end > d.size {
                return Err("copyBufferToBuffer range exceeds buffer size");
            }
            Ok(())
        }
        RecordedCmd::ClearBuffer {
            buffer,
            offset,
            size,
        } => {
            let b = inner.buffers.get(buffer).ok_or("unknown clear buffer")?;
            if b.destroyed || b.map_state != MapState::Unmapped {
                return Err("clearBuffer target is destroyed or mapped");
            }
            if (b.usage & BUF_COPY_DST) == 0 {
                return Err("clearBuffer target lacks COPY_DST");
            }
            let end = offset.checked_add(*size).ok_or("clearBuffer overflow")?;
            if end > b.size {
                return Err("clearBuffer range exceeds buffer size");
            }
            Ok(())
        }
        RecordedCmd::ComputePass | RecordedCmd::RenderPass => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// Lightweight Structural WGSL Validator (content-realm pre-validation)
// ---------------------------------------------------------------------------

fn validate_wgsl_source(source: &str) -> Result<Vec<(String, u32)>, String> {
    if source.len() > MAX_SHADER_BYTES {
        return Err("WGSL source exceeds max shader byte limit".into());
    }
    if source.as_bytes().contains(&0) {
        return Err("WGSL source must not contain NUL bytes".into());
    }
    if source.contains('#') {
        return Err("WGSL does not allow preprocessor '#' directives".into());
    }
    let mut stack: Vec<char> = Vec::new();
    for ch in source.chars() {
        match ch {
            '{' | '(' | '[' => {
                stack.push(ch);
                if stack.len() > MAX_SHADER_NESTING {
                    return Err("WGSL delimiter nesting exceeds limit".into());
                }
            }
            '}' | ')' | ']' => {
                let want = match ch {
                    '}' => '{',
                    ')' => '(',
                    ']' => '[',
                    _ => unreachable!(),
                };
                if stack.pop() != Some(want) {
                    return Err(format!("unmatched closing delimiter '{ch}' in WGSL"));
                }
            }
            _ => {}
        }
    }
    if !stack.is_empty() {
        return Err("unclosed delimiter in WGSL".into());
    }
    if source.trim().is_empty() {
        return Err("WGSL source is empty".into());
    }

    let mut eps = Vec::new();
    let mut pending_stage: Option<u32> = None;
    let tokens: Vec<&str> = source
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '@'))
        .filter(|t| !t.is_empty())
        .collect();
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i] {
            "@vertex" => pending_stage = Some(STAGE_VERTEX),
            "@fragment" => pending_stage = Some(STAGE_FRAGMENT),
            "@compute" => pending_stage = Some(STAGE_COMPUTE),
            "fn" => {
                if let Some(name) = tokens.get(i + 1) {
                    if let Some(stage) = pending_stage.take() {
                        eps.push(((*name).to_owned(), stage));
                    }
                }
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    Ok(eps)
}

// ---------------------------------------------------------------------------
// Conversion & Promise Helpers
// ---------------------------------------------------------------------------

fn resolved_promise(agent: &mut Agent, value: Value) -> JsResult<Value> {
    let p = agent.new_host_promise()?;
    agent.resolve_host_promise(p, value)?;
    Ok(Value::object(p))
}

fn rejected_promise(agent: &mut Agent, reason: Value) -> JsResult<Value> {
    let p = agent.new_host_promise()?;
    agent.reject_host_promise(p, reason);
    Ok(Value::object(p))
}

fn throw_dom(agent: &mut Agent, name: &str, msg: &str) -> JsResult<Value> {
    let err = dom_exception::new(agent, name, msg)?;
    Err(Abrupt::Throw(err))
}

fn to_lossy(agent: &mut Agent, value: Value) -> JsResult<String> {
    let s = to_dom_string(agent, value, DomStringConversion::Default)?;
    Ok(String::from_utf16_lossy(s.as_units()))
}

fn to_non_neg_u64(agent: &mut Agent, val: Value, name: &str) -> JsResult<u64> {
    let n = agent.to_number(val)?;
    if !n.is_finite() || n < 0.0 {
        return agent.type_error(&format!("{name} must be a non-negative finite number"));
    }
    Ok(n.trunc() as u64)
}

fn to_non_neg_u32(agent: &mut Agent, val: Value, name: &str) -> JsResult<u32> {
    let v = to_non_neg_u64(agent, val, name)?;
    u32::try_from(v).map_err(|_| {
        agent.throw(
            rustic_js::runtime::ErrorKind::RangeError,
            &format!("{name} exceeds u32"),
        )
    })
}

fn read_required_u64(agent: &mut Agent, obj: ObjectId, field: &str) -> JsResult<u64> {
    let k = agent.heap.key(field)?;
    let v = agent.get(obj, k)?;
    if v == Value::UNDEFINED {
        return agent.type_error(&format!("missing required field '{field}'"));
    }
    to_non_neg_u64(agent, v, field)
}

fn read_required_u32(agent: &mut Agent, obj: ObjectId, field: &str) -> JsResult<u32> {
    let k = agent.heap.key(field)?;
    let v = agent.get(obj, k)?;
    if v == Value::UNDEFINED {
        return agent.type_error(&format!("missing required field '{field}'"));
    }
    to_non_neg_u32(agent, v, field)
}

fn read_optional_u32(agent: &mut Agent, obj: ObjectId, field: &str) -> JsResult<Option<u32>> {
    let k = agent.heap.key(field)?;
    let v = agent.get(obj, k)?;
    if v == Value::UNDEFINED {
        return Ok(None);
    }
    Ok(Some(to_non_neg_u32(agent, v, field)?))
}

fn read_optional_bool(agent: &mut Agent, obj: ObjectId, field: &str) -> JsResult<bool> {
    let k = agent.heap.key(field)?;
    let v = agent.get(obj, k)?;
    Ok(v != Value::UNDEFINED && agent.to_boolean(v))
}

fn read_required_string(agent: &mut Agent, obj: ObjectId, field: &str) -> JsResult<String> {
    let k = agent.heap.key(field)?;
    let v = agent.get(obj, k)?;
    if v == Value::UNDEFINED {
        return agent.type_error(&format!("missing required field '{field}'"));
    }
    to_lossy(agent, v)
}

fn read_optional_string(agent: &mut Agent, obj: ObjectId, field: &str) -> JsResult<Option<String>> {
    let k = agent.heap.key(field)?;
    let v = agent.get(obj, k)?;
    if v == Value::UNDEFINED {
        return Ok(None);
    }
    Ok(Some(to_lossy(agent, v)?))
}

fn read_extent_3d(agent: &mut Agent, desc: ObjectId) -> JsResult<(u32, u32, u32)> {
    let size_k = agent.heap.key("size")?;
    let size_v = agent.get(desc, size_k)?;
    let Some(size_obj) = size_v.as_object() else {
        return agent.type_error("GPUTextureDescriptor.size must be an object or array");
    };
    let width_k = agent.heap.key("width")?;
    let width_v = agent.get(size_obj, width_k)?;
    if width_v != Value::UNDEFINED {
        let w = to_non_neg_u32(agent, width_v, "size.width")?;
        let h = read_optional_u32(agent, size_obj, "height")?.unwrap_or(1);
        let d = read_optional_u32(agent, size_obj, "depthOrArrayLayers")?.unwrap_or(1);
        return Ok((w, h, d));
    }
    let k0 = agent.heap.key("0")?;
    let k1 = agent.heap.key("1")?;
    let k2 = agent.heap.key("2")?;
    let v0 = agent.get(size_obj, k0)?;
    if v0 == Value::UNDEFINED {
        return agent.type_error("GPUTextureDescriptor.size requires width");
    }
    let w = to_non_neg_u32(agent, v0, "size[0]")?;
    let v1 = agent.get(size_obj, k1)?;
    let h = if v1 == Value::UNDEFINED {
        1
    } else {
        to_non_neg_u32(agent, v1, "size[1]")?
    };
    let v2 = agent.get(size_obj, k2)?;
    let d = if v2 == Value::UNDEFINED {
        1
    } else {
        to_non_neg_u32(agent, v2, "size[2]")?
    };
    Ok((w, h, d))
}
