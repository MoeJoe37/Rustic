//! Sandboxed GPU-process WebGPU and WGSL engine (`graphics.webgpu`).
//!
//! Provides bounded, validated WebGPU resource management, WGSL shader
//! validation, command encoding, error scopes, and device-loss handling.
//! When a native `wgpu` driver (Vulkan, Metal, Direct3D 12) is available,
//! WGSL modules are also compiled through `wgpu::Device::create_shader_module`
//! inside a validation error scope so driver/Naga diagnostics are captured as
//! [`WebGpuError::ShaderValidation`] without panicking. On headless machines
//! without a native driver, all structural validation, limit enforcement,
//! resource accounting, and deterministic buffer/pass operations execute on
//! bounded CPU shadow storage.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::ops::{BitOr, BitOrAssign};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::{AdapterChoice, AdapterInfo, backend_name, block_on, describe};

/// Strict per-device resource and validation budgets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WebGpuLimits {
    /// Maximum size of a single [`GpuBuffer`] in bytes.
    pub max_buffer_size: u64,
    /// Maximum width or height of a 2D [`GpuTexture`] in texels.
    pub max_texture_dimension_2d: u32,
    /// Maximum array layers for a [`GpuTexture`].
    pub max_texture_array_layers: u32,
    /// Maximum bind groups per pipeline / pass.
    pub max_bind_groups: u32,
    /// Maximum bindings in a single [`GpuBindGroupLayout`] or [`GpuBindGroup`].
    pub max_bindings_per_bind_group: u32,
    /// Maximum WGSL source size in bytes.
    pub max_shader_bytes: usize,
    /// Maximum delimiter/comment nesting depth in WGSL source.
    pub max_shader_nesting: usize,
    /// Maximum `@workgroup_size` X dimension.
    pub max_compute_workgroup_size_x: u32,
    /// Maximum `@workgroup_size` Y dimension.
    pub max_compute_workgroup_size_y: u32,
    /// Maximum `@workgroup_size` Z dimension.
    pub max_compute_workgroup_size_z: u32,
    /// Maximum product `x * y * z` for `@workgroup_size`.
    pub max_compute_invocations_per_workgroup: u32,
    /// Maximum workgroups per dimension in `dispatch_workgroups`.
    pub max_compute_workgroups_per_dimension: u32,
    /// Maximum command buffers accepted in a single [`GpuQueue::submit`].
    pub max_command_buffers: usize,
    /// Maximum recorded commands per [`GpuCommandEncoder`].
    pub max_commands_per_encoder: usize,
    /// Maximum nested error scopes on a [`WebGpuDevice`].
    pub max_error_scope_depth: usize,
    /// Maximum total bytes allocated across all live buffers and textures on one device.
    pub max_total_allocated_bytes: u64,
}

impl Default for WebGpuLimits {
    fn default() -> Self {
        Self {
            max_buffer_size: 16 * 1024 * 1024,
            max_texture_dimension_2d: 8192,
            max_texture_array_layers: 256,
            max_bind_groups: 4,
            max_bindings_per_bind_group: 16,
            max_shader_bytes: 256 * 1024,
            max_shader_nesting: 64,
            max_compute_workgroup_size_x: 256,
            max_compute_workgroup_size_y: 256,
            max_compute_workgroup_size_z: 64,
            max_compute_invocations_per_workgroup: 256,
            max_compute_workgroups_per_dimension: 65_535,
            max_command_buffers: 64,
            max_commands_per_encoder: 4096,
            max_error_scope_depth: 32,
            max_total_allocated_bytes: 64 * 1024 * 1024,
        }
    }
}

/// Filter category for [`WebGpuDevice::push_error_scope`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WebGpuErrorFilter {
    /// Validation and shader validation errors.
    Validation,
    /// Allocation and budget out-of-memory errors.
    OutOfMemory,
    /// Internal or driver errors.
    Internal,
}

/// Errors produced by WebGPU validation, shader compilation, or execution.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WebGpuError {
    /// No usable GPU adapter matched the requested [`AdapterChoice`].
    NoAdapter(String),
    /// The device has been lost or destroyed.
    DeviceLost,
    /// A WebGPU API validation rule was violated.
    Validation(String),
    /// WGSL shader source failed structural or compiler validation.
    ShaderValidation(String),
    /// A resource allocation exceeded device memory budgets.
    OutOfMemory(String),
    /// A configured [`WebGpuLimits`] threshold was exceeded.
    LimitExceeded(String),
    /// An operation was invoked in an invalid object state (e.g. mapped buffer, finished encoder).
    InvalidState(String),
    /// An internal or backend driver error occurred.
    Internal(String),
}

impl WebGpuError {
    fn matches_filter(&self, filter: WebGpuErrorFilter) -> bool {
        match filter {
            WebGpuErrorFilter::Validation => matches!(
                self,
                Self::Validation(_)
                    | Self::ShaderValidation(_)
                    | Self::LimitExceeded(_)
                    | Self::InvalidState(_)
            ),
            WebGpuErrorFilter::OutOfMemory => matches!(self, Self::OutOfMemory(_)),
            WebGpuErrorFilter::Internal => matches!(self, Self::Internal(_)),
        }
    }
}

impl fmt::Display for WebGpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoAdapter(msg) => write!(f, "no WebGPU adapter: {msg}"),
            Self::DeviceLost => f.write_str("WebGPU device was lost"),
            Self::Validation(msg) => write!(f, "WebGPU validation error: {msg}"),
            Self::ShaderValidation(msg) => write!(f, "WGSL validation error: {msg}"),
            Self::OutOfMemory(msg) => write!(f, "WebGPU out of memory: {msg}"),
            Self::LimitExceeded(msg) => write!(f, "WebGPU limit exceeded: {msg}"),
            Self::InvalidState(msg) => write!(f, "WebGPU invalid state: {msg}"),
            Self::Internal(msg) => write!(f, "WebGPU internal error: {msg}"),
        }
    }
}

impl Error for WebGpuError {}

// ---------------------------------------------------------------------------
// Bitflags (BufferUsage, TextureUsage, ShaderStage, MapMode)
// ---------------------------------------------------------------------------

/// `GPUBufferUsage` bitmask.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct BufferUsage(u32);

impl BufferUsage {
    /// Buffer can be mapped for reading.
    pub const MAP_READ: Self = Self(0x0001);
    /// Buffer can be mapped for writing.
    pub const MAP_WRITE: Self = Self(0x0002);
    /// Buffer can be used as the source of a copy operation.
    pub const COPY_SRC: Self = Self(0x0004);
    /// Buffer can be used as the destination of a copy or `write_buffer` operation.
    pub const COPY_DST: Self = Self(0x0008);
    /// Buffer can be used as an index buffer.
    pub const INDEX: Self = Self(0x0010);
    /// Buffer can be used as a vertex buffer.
    pub const VERTEX: Self = Self(0x0020);
    /// Buffer can be bound as a uniform buffer.
    pub const UNIFORM: Self = Self(0x0040);
    /// Buffer can be bound as a storage buffer.
    pub const STORAGE: Self = Self(0x0080);
    /// Buffer can be used for indirect draw/dispatch commands.
    pub const INDIRECT: Self = Self(0x0100);
    /// Buffer can receive query resolve results.
    pub const QUERY_RESOLVE: Self = Self(0x0200);

    const ALL_BITS: u32 = 0x03FF;

    /// Construct from raw WebGPU bitmask bits.
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// Return the raw bitmask value.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Whether all bits in `other` are present in `self`.
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Whether any bit in `other` is present in `self`.
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Validate WebGPU buffer usage combination rules.
    pub fn validate(self) -> Result<(), WebGpuError> {
        if self.0 == 0 {
            return Err(WebGpuError::Validation(
                "buffer usage must not be empty".into(),
            ));
        }
        if (self.0 & !Self::ALL_BITS) != 0 {
            return Err(WebGpuError::Validation(format!(
                "unknown buffer usage bits: 0x{:x}",
                self.0 & !Self::ALL_BITS
            )));
        }
        if self.contains(Self::MAP_READ) && (self.0 & !(Self::MAP_READ.0 | Self::COPY_DST.0)) != 0 {
            return Err(WebGpuError::Validation(
                "MAP_READ can only be combined with COPY_DST".into(),
            ));
        }
        if self.contains(Self::MAP_WRITE) && (self.0 & !(Self::MAP_WRITE.0 | Self::COPY_SRC.0)) != 0
        {
            return Err(WebGpuError::Validation(
                "MAP_WRITE can only be combined with COPY_SRC".into(),
            ));
        }
        Ok(())
    }
}

impl BitOr for BufferUsage {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for BufferUsage {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// `GPUTextureUsage` bitmask.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct TextureUsage(u32);

impl TextureUsage {
    /// Texture can be used as a copy source.
    pub const COPY_SRC: Self = Self(0x01);
    /// Texture can be used as a copy destination.
    pub const COPY_DST: Self = Self(0x02);
    /// Texture can be sampled in a shader.
    pub const TEXTURE_BINDING: Self = Self(0x04);
    /// Texture can be bound as a storage texture.
    pub const STORAGE_BINDING: Self = Self(0x08);
    /// Texture can be used as a render pass attachment.
    pub const RENDER_ATTACHMENT: Self = Self(0x10);

    const ALL_BITS: u32 = 0x1F;

    /// Construct from raw WebGPU bitmask bits.
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// Return the raw bitmask value.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Whether all bits in `other` are present in `self`.
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Validate WebGPU texture usage bits.
    pub fn validate(self) -> Result<(), WebGpuError> {
        if self.0 == 0 {
            return Err(WebGpuError::Validation(
                "texture usage must not be empty".into(),
            ));
        }
        if (self.0 & !Self::ALL_BITS) != 0 {
            return Err(WebGpuError::Validation(format!(
                "unknown texture usage bits: 0x{:x}",
                self.0 & !Self::ALL_BITS
            )));
        }
        Ok(())
    }
}

impl BitOr for TextureUsage {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

/// `GPUShaderStage` visibility bitmask.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct ShaderStage(u32);

impl ShaderStage {
    /// Vertex shader stage.
    pub const VERTEX: Self = Self(0x1);
    /// Fragment shader stage.
    pub const FRAGMENT: Self = Self(0x2);
    /// Compute shader stage.
    pub const COMPUTE: Self = Self(0x4);

    const ALL_BITS: u32 = 0x7;

    /// Construct from raw bitmask bits.
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// Return the raw bitmask value.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Validate stage visibility bits.
    pub fn validate(self) -> Result<(), WebGpuError> {
        if self.0 == 0 || (self.0 & !Self::ALL_BITS) != 0 {
            return Err(WebGpuError::Validation(format!(
                "invalid shader stage visibility: 0x{:x}",
                self.0
            )));
        }
        Ok(())
    }
}

impl BitOr for ShaderStage {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

/// `GPUMapMode` bitmask.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum MapMode {
    /// Map buffer for CPU reading.
    Read = 1,
    /// Map buffer for CPU writing.
    Write = 2,
}

/// Mapping lifecycle state of a [`GpuBuffer`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BufferMapState {
    /// Buffer is unmapped and usable by GPU commands.
    Unmapped,
    /// Buffer mapping is pending.
    Pending,
    /// Buffer is mapped for CPU access.
    Mapped(MapMode),
}

/// Supported WebGPU texture formats.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum TextureFormat {
    /// 8-bit unsigned normalized RGBA.
    Rgba8Unorm,
    /// 8-bit unsigned normalized sRGB RGBA.
    Rgba8UnormSrgb,
    /// 8-bit unsigned normalized BGRA.
    Bgra8Unorm,
    /// 8-bit unsigned normalized sRGB BGRA.
    Bgra8UnormSrgb,
    /// 32-bit float single channel.
    R32Float,
    /// 32-bit float RGBA.
    Rgba32Float,
    /// 24-bit depth.
    Depth24Plus,
    /// 32-bit float depth.
    Depth32Float,
}

impl TextureFormat {
    /// Bytes per texel for budget accounting.
    pub const fn bytes_per_pixel(self) -> u64 {
        match self {
            Self::Rgba8Unorm
            | Self::Rgba8UnormSrgb
            | Self::Bgra8Unorm
            | Self::Bgra8UnormSrgb
            | Self::R32Float
            | Self::Depth24Plus
            | Self::Depth32Float => 4,
            Self::Rgba32Float => 16,
        }
    }

    /// Canonical WebGPU format string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rgba8Unorm => "rgba8unorm",
            Self::Rgba8UnormSrgb => "rgba8unorm-srgb",
            Self::Bgra8Unorm => "bgra8unorm",
            Self::Bgra8UnormSrgb => "bgra8unorm-srgb",
            Self::R32Float => "r32float",
            Self::Rgba32Float => "rgba32float",
            Self::Depth24Plus => "depth24plus",
            Self::Depth32Float => "depth32float",
        }
    }
}

// ---------------------------------------------------------------------------
// Opaque Resource IDs
// ---------------------------------------------------------------------------

/// Opaque handle for a [`GpuBuffer`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct GpuBufferId(u64);

/// Opaque handle for a [`GpuTexture`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct GpuTextureId(u64);

/// Opaque handle for a [`GpuShaderModule`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct GpuShaderModuleId(u64);

/// Opaque handle for a [`GpuBindGroupLayout`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct GpuBindGroupLayoutId(u64);

/// Opaque handle for a [`GpuBindGroup`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct GpuBindGroupId(u64);

/// Opaque handle for a [`GpuComputePipeline`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct GpuComputePipelineId(u64);

/// Opaque handle for a [`GpuRenderPipeline`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct GpuRenderPipelineId(u64);

// ---------------------------------------------------------------------------
// WGSL Structural Validation
// ---------------------------------------------------------------------------

/// WGSL entry point pipeline stage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WgslStage {
    /// `@vertex` entry point.
    Vertex,
    /// `@fragment` entry point.
    Fragment,
    /// `@compute` entry point.
    Compute,
}

/// Extracted WGSL entry point metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WgslEntryPoint {
    /// Entry point function name.
    pub name: String,
    /// Pipeline stage attribute.
    pub stage: WgslStage,
    /// Parsed `@workgroup_size(x, y, z)` for `@compute` entry points.
    pub workgroup_size: Option<[u32; 3]>,
}

/// Summary produced by [`validate_wgsl_module`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WgslValidationInfo {
    /// All validated entry points in declaration order.
    pub entry_points: Vec<WgslEntryPoint>,
    /// Source byte length.
    pub byte_len: usize,
    /// Maximum delimiter nesting depth observed.
    pub max_nesting: usize,
}

/// Validate WGSL shader source structurally against `limits`.
///
/// Checks source size, NUL bytes, balanced comments and delimiters up to
/// `limits.max_shader_nesting`, rejects disallowed preprocessor/assembly
/// constructs, extracts `@vertex`/`@fragment`/`@compute` entry points, and
/// validates `@workgroup_size` dimensions and invocation count against
/// `limits`.
pub fn validate_wgsl_module(
    source: &str,
    limits: &WebGpuLimits,
) -> Result<WgslValidationInfo, WebGpuError> {
    if source.len() > limits.max_shader_bytes {
        return Err(WebGpuError::LimitExceeded(format!(
            "WGSL shader size {} exceeds max_shader_bytes {}",
            source.len(),
            limits.max_shader_bytes
        )));
    }
    if source.as_bytes().contains(&0) {
        return Err(WebGpuError::ShaderValidation(
            "WGSL source must not contain NUL bytes".into(),
        ));
    }

    let stripped = strip_wgsl_comments(source, limits.max_shader_nesting)?;
    if stripped.trim().is_empty() {
        return Err(WebGpuError::ShaderValidation(
            "WGSL shader source is empty".into(),
        ));
    }

    let max_nesting = check_balanced_delimiters(&stripped, limits.max_shader_nesting)?;
    check_disallowed_constructs(&stripped)?;
    let entry_points = extract_entry_points(&stripped, limits)?;

    Ok(WgslValidationInfo {
        entry_points,
        byte_len: source.len(),
        max_nesting,
    })
}

fn strip_wgsl_comments(source: &str, max_nesting: usize) -> Result<String, WebGpuError> {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    let mut block_depth: usize = 0;

    while i < bytes.len() {
        if block_depth > 0 {
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                block_depth = block_depth.saturating_add(1);
                if block_depth > max_nesting {
                    return Err(WebGpuError::LimitExceeded(format!(
                        "WGSL block comment nesting exceeds limit {max_nesting}"
                    )));
                }
                i += 2;
                continue;
            }
            if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                block_depth -= 1;
                out.push(' ');
                i += 2;
                continue;
            }
            if bytes[i] == b'\n' {
                out.push('\n');
            }
            i += 1;
            continue;
        }

        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            block_depth = 1;
            i += 2;
            continue;
        }
        let ch = source[i..]
            .chars()
            .next()
            .ok_or_else(|| WebGpuError::ShaderValidation("unexpected end of WGSL source".into()))?;
        out.push(ch);
        i += ch.len_utf8();
    }

    if block_depth > 0 {
        return Err(WebGpuError::ShaderValidation(
            "unterminated WGSL block comment".into(),
        ));
    }
    Ok(out)
}

fn check_balanced_delimiters(source: &str, max_nesting: usize) -> Result<usize, WebGpuError> {
    let mut stack: Vec<char> = Vec::new();
    let mut max_depth: usize = 0;
    for ch in source.chars() {
        match ch {
            '{' | '(' | '[' => {
                stack.push(ch);
                if stack.len() > max_nesting {
                    return Err(WebGpuError::LimitExceeded(format!(
                        "WGSL delimiter nesting exceeds limit {max_nesting}"
                    )));
                }
                if stack.len() > max_depth {
                    max_depth = stack.len();
                }
            }
            '}' | ')' | ']' => {
                let expected = match ch {
                    '}' => '{',
                    ')' => '(',
                    ']' => '[',
                    _ => unreachable!(),
                };
                match stack.pop() {
                    Some(open) if open == expected => {}
                    _ => {
                        return Err(WebGpuError::ShaderValidation(format!(
                            "unmatched closing delimiter '{ch}' in WGSL"
                        )));
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(unclosed) = stack.pop() {
        return Err(WebGpuError::ShaderValidation(format!(
            "unclosed delimiter '{unclosed}' in WGSL"
        )));
    }
    Ok(max_depth)
}

fn check_disallowed_constructs(source: &str) -> Result<(), WebGpuError> {
    for line in source.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            return Err(WebGpuError::ShaderValidation(
                "preprocessor directives are not valid WGSL".into(),
            ));
        }
    }
    if source.contains("__asm") || source.contains("asm(") || source.contains("asm {") {
        return Err(WebGpuError::ShaderValidation(
            "inline assembly constructs are disallowed in WGSL".into(),
        ));
    }
    Ok(())
}

#[derive(Debug)]
enum Token<'a> {
    At,
    LParen,
    RParen,
    LBrace,
    RBrace,
    Comma,
    Ident(&'a str),
    Other,
}

fn tokenize_wgsl(source: &str) -> Vec<Token<'_>> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match b {
            b'@' => {
                tokens.push(Token::At);
                i += 1;
            }
            b'(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            b'{' => {
                tokens.push(Token::LBrace);
                i += 1;
            }
            b'}' => {
                tokens.push(Token::RBrace);
                i += 1;
            }
            b',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            _ if b.is_ascii_alphanumeric() || b == b'_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                tokens.push(Token::Ident(&source[start..i]));
            }
            _ => {
                tokens.push(Token::Other);
                i += 1;
            }
        }
    }
    tokens
}

fn is_valid_wgsl_ident(ident: &str) -> bool {
    let mut chars = ident.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn parse_wgsl_u32(raw: &str) -> Result<u32, WebGpuError> {
    let trimmed = raw
        .strip_suffix('u')
        .or_else(|| raw.strip_suffix('i'))
        .unwrap_or(raw);
    let value = trimmed.parse::<u32>().map_err(|_| {
        WebGpuError::ShaderValidation(format!("invalid @workgroup_size literal '{raw}'"))
    })?;
    if value == 0 {
        return Err(WebGpuError::ShaderValidation(
            "@workgroup_size dimensions must be greater than 0".into(),
        ));
    }
    Ok(value)
}

fn validate_workgroup_size(dims: [u32; 3], limits: &WebGpuLimits) -> Result<(), WebGpuError> {
    if dims[0] > limits.max_compute_workgroup_size_x {
        return Err(WebGpuError::LimitExceeded(format!(
            "@workgroup_size x={} exceeds limit {}",
            dims[0], limits.max_compute_workgroup_size_x
        )));
    }
    if dims[1] > limits.max_compute_workgroup_size_y {
        return Err(WebGpuError::LimitExceeded(format!(
            "@workgroup_size y={} exceeds limit {}",
            dims[1], limits.max_compute_workgroup_size_y
        )));
    }
    if dims[2] > limits.max_compute_workgroup_size_z {
        return Err(WebGpuError::LimitExceeded(format!(
            "@workgroup_size z={} exceeds limit {}",
            dims[2], limits.max_compute_workgroup_size_z
        )));
    }
    let total = dims[0]
        .checked_mul(dims[1])
        .and_then(|xy| xy.checked_mul(dims[2]))
        .ok_or_else(|| {
            WebGpuError::LimitExceeded("@workgroup_size invocation count overflow".into())
        })?;
    if total > limits.max_compute_invocations_per_workgroup {
        return Err(WebGpuError::LimitExceeded(format!(
            "@workgroup_size total invocations {total} exceeds limit {}",
            limits.max_compute_invocations_per_workgroup
        )));
    }
    Ok(())
}

fn extract_entry_points(
    source: &str,
    limits: &WebGpuLimits,
) -> Result<Vec<WgslEntryPoint>, WebGpuError> {
    let tokens = tokenize_wgsl(source);
    let mut entry_points: Vec<WgslEntryPoint> = Vec::new();
    let mut pending_stage: Option<WgslStage> = None;
    let mut pending_workgroup: Option<[u32; 3]> = None;
    let mut brace_depth: usize = 0;
    let mut i = 0;

    while i < tokens.len() {
        match tokens[i] {
            Token::LBrace => {
                brace_depth += 1;
                i += 1;
            }
            Token::RBrace => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
            }
            Token::At if brace_depth == 0 => {
                let Some(Token::Ident(attr)) = tokens.get(i + 1) else {
                    return Err(WebGpuError::ShaderValidation(
                        "expected attribute name after '@'".into(),
                    ));
                };
                match *attr {
                    "vertex" => {
                        if pending_stage.is_some() {
                            return Err(WebGpuError::ShaderValidation(
                                "conflicting pipeline stage attributes on entry point".into(),
                            ));
                        }
                        pending_stage = Some(WgslStage::Vertex);
                        i += 2;
                    }
                    "fragment" => {
                        if pending_stage.is_some() {
                            return Err(WebGpuError::ShaderValidation(
                                "conflicting pipeline stage attributes on entry point".into(),
                            ));
                        }
                        pending_stage = Some(WgslStage::Fragment);
                        i += 2;
                    }
                    "compute" => {
                        if pending_stage.is_some() {
                            return Err(WebGpuError::ShaderValidation(
                                "conflicting pipeline stage attributes on entry point".into(),
                            ));
                        }
                        pending_stage = Some(WgslStage::Compute);
                        i += 2;
                    }
                    "workgroup_size" => {
                        if !matches!(tokens.get(i + 2), Some(Token::LParen)) {
                            return Err(WebGpuError::ShaderValidation(
                                "@workgroup_size requires parenthesized dimensions".into(),
                            ));
                        }
                        let mut j = i + 3;
                        let mut dims = Vec::new();
                        while j < tokens.len() {
                            match tokens[j] {
                                Token::RParen => {
                                    j += 1;
                                    break;
                                }
                                Token::Ident(val) => {
                                    dims.push(parse_wgsl_u32(val)?);
                                    j += 1;
                                }
                                Token::Comma => {
                                    j += 1;
                                }
                                _ => {
                                    return Err(WebGpuError::ShaderValidation(
                                        "invalid token inside @workgroup_size(...)".into(),
                                    ));
                                }
                            }
                        }
                        if dims.is_empty() || dims.len() > 3 {
                            return Err(WebGpuError::ShaderValidation(
                                "@workgroup_size expects 1 to 3 dimensions".into(),
                            ));
                        }
                        let size = [
                            dims[0],
                            dims.get(1).copied().unwrap_or(1),
                            dims.get(2).copied().unwrap_or(1),
                        ];
                        validate_workgroup_size(size, limits)?;
                        pending_workgroup = Some(size);
                        i = j;
                    }
                    _ => {
                        i += 2;
                    }
                }
            }
            Token::Ident("fn") if brace_depth == 0 => {
                let Some(Token::Ident(name)) = tokens.get(i + 1) else {
                    return Err(WebGpuError::ShaderValidation(
                        "expected function identifier after 'fn'".into(),
                    ));
                };
                if !is_valid_wgsl_ident(name) {
                    return Err(WebGpuError::ShaderValidation(format!(
                        "invalid WGSL function name '{name}'"
                    )));
                }
                if let Some(stage) = pending_stage.take() {
                    let wg = pending_workgroup.take();
                    if stage == WgslStage::Compute && wg.is_none() {
                        return Err(WebGpuError::ShaderValidation(format!(
                            "@compute entry point '{name}' requires @workgroup_size"
                        )));
                    }
                    if stage != WgslStage::Compute && wg.is_some() {
                        return Err(WebGpuError::ShaderValidation(format!(
                            "non-compute entry point '{name}' must not have @workgroup_size"
                        )));
                    }
                    if entry_points.iter().any(|ep| ep.name == *name) {
                        return Err(WebGpuError::ShaderValidation(format!(
                            "duplicate WGSL entry point '{name}'"
                        )));
                    }
                    entry_points.push(WgslEntryPoint {
                        name: (*name).to_owned(),
                        stage,
                        workgroup_size: wg,
                    });
                } else if pending_workgroup.take().is_some() {
                    return Err(WebGpuError::ShaderValidation(format!(
                        "@workgroup_size on '{name}' requires @compute"
                    )));
                }
                i += 2;
            }
            _ => {
                i += 1;
            }
        }
    }

    if pending_stage.is_some() || pending_workgroup.is_some() {
        return Err(WebGpuError::ShaderValidation(
            "dangling entry-point attribute without a following 'fn' declaration".into(),
        ));
    }

    Ok(entry_points)
}

// ---------------------------------------------------------------------------
// Resource Descriptors & Metadata
// ---------------------------------------------------------------------------

/// Descriptor for [`WebGpuDevice::create_buffer`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BufferDescriptor {
    /// Optional debug label.
    pub label: Option<String>,
    /// Size of the buffer in bytes.
    pub size: u64,
    /// Allowed usage bitmask.
    pub usage: BufferUsage,
    /// Whether the buffer starts mapped for writing.
    pub mapped_at_creation: bool,
}

/// Metadata for a live GPU buffer.
#[derive(Clone, Debug)]
pub struct GpuBuffer {
    id: GpuBufferId,
    label: Option<String>,
    size: u64,
    usage: BufferUsage,
    map_state: BufferMapState,
    destroyed: bool,
    shadow: Vec<u8>,
}

impl GpuBuffer {
    /// Opaque buffer handle.
    pub const fn id(&self) -> GpuBufferId {
        self.id
    }

    /// Optional debug label.
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// Buffer size in bytes.
    pub const fn size(&self) -> u64 {
        self.size
    }

    /// Buffer usage flags.
    pub const fn usage(&self) -> BufferUsage {
        self.usage
    }

    /// Current mapping state.
    pub const fn map_state(&self) -> BufferMapState {
        self.map_state
    }

    /// Whether the buffer has been destroyed.
    pub const fn is_destroyed(&self) -> bool {
        self.destroyed
    }
}

/// Descriptor for [`WebGpuDevice::create_texture`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextureDescriptor {
    /// Optional debug label.
    pub label: Option<String>,
    /// Texture width in texels (must be >= 1).
    pub width: u32,
    /// Texture height in texels (must be >= 1).
    pub height: u32,
    /// Depth or array layer count (must be >= 1).
    pub depth_or_array_layers: u32,
    /// Mip level count (must be >= 1).
    pub mip_level_count: u32,
    /// Texel format.
    pub format: TextureFormat,
    /// Allowed usage bitmask.
    pub usage: TextureUsage,
}

/// Metadata for a live GPU texture.
#[derive(Clone, Debug)]
pub struct GpuTexture {
    id: GpuTextureId,
    label: Option<String>,
    width: u32,
    height: u32,
    depth_or_array_layers: u32,
    mip_level_count: u32,
    format: TextureFormat,
    usage: TextureUsage,
    tracked_bytes: u64,
    destroyed: bool,
}

impl GpuTexture {
    /// Opaque texture handle.
    pub const fn id(&self) -> GpuTextureId {
        self.id
    }

    /// Optional debug label.
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// Width in texels.
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Height in texels.
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Depth or array layers.
    pub const fn depth_or_array_layers(&self) -> u32 {
        self.depth_or_array_layers
    }

    /// Mip level count.
    pub const fn mip_level_count(&self) -> u32 {
        self.mip_level_count
    }

    /// Texel format.
    pub const fn format(&self) -> TextureFormat {
        self.format
    }

    /// Usage flags.
    pub const fn usage(&self) -> TextureUsage {
        self.usage
    }

    /// Whether the texture has been destroyed.
    pub const fn is_destroyed(&self) -> bool {
        self.destroyed
    }
}

/// Descriptor for [`WebGpuDevice::create_shader_module`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShaderModuleDescriptor {
    /// Optional debug label.
    pub label: Option<String>,
    /// WGSL shader source text.
    pub code: String,
}

/// Validated WGSL shader module.
#[derive(Clone, Debug)]
pub struct GpuShaderModule {
    id: GpuShaderModuleId,
    label: Option<String>,
    validation: WgslValidationInfo,
}

impl GpuShaderModule {
    /// Opaque shader module handle.
    pub const fn id(&self) -> GpuShaderModuleId {
        self.id
    }

    /// Optional debug label.
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// Structural WGSL validation metadata.
    pub fn validation(&self) -> &WgslValidationInfo {
        &self.validation
    }

    /// Look up an entry point by name and stage.
    pub fn entry_point(&self, name: &str, stage: WgslStage) -> Option<&WgslEntryPoint> {
        self.validation
            .entry_points
            .iter()
            .find(|ep| ep.name == name && ep.stage == stage)
    }
}

/// Binding resource kind for a [`BindGroupLayoutEntry`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BindingType {
    /// Uniform buffer binding.
    UniformBuffer,
    /// Storage buffer binding.
    StorageBuffer {
        /// Whether the storage buffer is read-only.
        read_only: bool,
    },
    /// Sampled texture binding.
    SampledTexture,
    /// Storage texture binding.
    StorageTexture,
}

/// Single entry in a [`BindGroupLayoutDescriptor`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BindGroupLayoutEntry {
    /// Binding index (`@binding(N)`).
    pub binding: u32,
    /// Shader stages that may access this binding.
    pub visibility: ShaderStage,
    /// Expected binding resource kind.
    pub ty: BindingType,
}

/// Descriptor for [`WebGpuDevice::create_bind_group_layout`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BindGroupLayoutDescriptor {
    /// Optional debug label.
    pub label: Option<String>,
    /// Layout entries.
    pub entries: Vec<BindGroupLayoutEntry>,
}

/// Validated bind group layout.
#[derive(Clone, Debug)]
pub struct GpuBindGroupLayout {
    id: GpuBindGroupLayoutId,
    label: Option<String>,
    entries: Vec<BindGroupLayoutEntry>,
}

impl GpuBindGroupLayout {
    /// Opaque layout handle.
    pub const fn id(&self) -> GpuBindGroupLayoutId {
        self.id
    }

    /// Optional debug label.
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// Layout entries.
    pub fn entries(&self) -> &[BindGroupLayoutEntry] {
        &self.entries
    }
}

/// Concrete resource bound to a [`BindGroupEntry`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BindingResource {
    /// A slice of a [`GpuBuffer`].
    Buffer {
        /// Target buffer ID.
        buffer: GpuBufferId,
        /// Byte offset into the buffer.
        offset: u64,
        /// Optional byte size (`None` binds through end of buffer).
        size: Option<u64>,
    },
    /// A [`GpuTexture`].
    Texture(GpuTextureId),
}

/// Single entry in a [`BindGroupDescriptor`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BindGroupEntry {
    /// Binding index matching the layout.
    pub binding: u32,
    /// Bound resource.
    pub resource: BindingResource,
}

/// Descriptor for [`WebGpuDevice::create_bind_group`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BindGroupDescriptor {
    /// Optional debug label.
    pub label: Option<String>,
    /// Matching layout handle.
    pub layout: GpuBindGroupLayoutId,
    /// Concrete bindings.
    pub entries: Vec<BindGroupEntry>,
}

/// Validated bind group.
#[derive(Clone, Debug)]
pub struct GpuBindGroup {
    id: GpuBindGroupId,
    label: Option<String>,
    layout: GpuBindGroupLayoutId,
    entries: Vec<BindGroupEntry>,
}

impl GpuBindGroup {
    /// Opaque bind group handle.
    pub const fn id(&self) -> GpuBindGroupId {
        self.id
    }

    /// Optional debug label.
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// Associated layout handle.
    pub const fn layout(&self) -> GpuBindGroupLayoutId {
        self.layout
    }

    /// Bound entries.
    pub fn entries(&self) -> &[BindGroupEntry] {
        &self.entries
    }
}

/// Descriptor for [`WebGpuDevice::create_compute_pipeline`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComputePipelineDescriptor {
    /// Optional debug label.
    pub label: Option<String>,
    /// Bind group layouts indexed by `@group(i)`.
    pub bind_group_layouts: Vec<GpuBindGroupLayoutId>,
    /// Shader module containing the `@compute` entry point.
    pub module: GpuShaderModuleId,
    /// Name of the `@compute` entry point function.
    pub entry_point: String,
}

/// Validated compute pipeline.
#[derive(Clone, Debug)]
pub struct GpuComputePipeline {
    id: GpuComputePipelineId,
    label: Option<String>,
    bind_group_layouts: Vec<GpuBindGroupLayoutId>,
    module: GpuShaderModuleId,
    entry_point: String,
    workgroup_size: [u32; 3],
}

impl GpuComputePipeline {
    /// Opaque compute pipeline handle.
    pub const fn id(&self) -> GpuComputePipelineId {
        self.id
    }

    /// Optional debug label.
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// Shader module handle.
    pub const fn module(&self) -> GpuShaderModuleId {
        self.module
    }

    /// Entry point name.
    pub fn entry_point(&self) -> &str {
        &self.entry_point
    }

    /// Validated `@workgroup_size`.
    pub const fn workgroup_size(&self) -> [u32; 3] {
        self.workgroup_size
    }
}

/// Descriptor for [`WebGpuDevice::create_render_pipeline`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RenderPipelineDescriptor {
    /// Optional debug label.
    pub label: Option<String>,
    /// Bind group layouts indexed by `@group(i)`.
    pub bind_group_layouts: Vec<GpuBindGroupLayoutId>,
    /// Shader module containing the `@vertex` entry point.
    pub vertex_module: GpuShaderModuleId,
    /// Name of the `@vertex` entry point function.
    pub vertex_entry_point: String,
    /// Optional shader module containing the `@fragment` entry point.
    pub fragment_module: Option<GpuShaderModuleId>,
    /// Optional name of the `@fragment` entry point function.
    pub fragment_entry_point: Option<String>,
    /// Target color attachment format.
    pub color_format: TextureFormat,
}

/// Validated render pipeline.
#[derive(Clone, Debug)]
pub struct GpuRenderPipeline {
    id: GpuRenderPipelineId,
    label: Option<String>,
    bind_group_layouts: Vec<GpuBindGroupLayoutId>,
    color_format: TextureFormat,
}

impl GpuRenderPipeline {
    /// Opaque render pipeline handle.
    pub const fn id(&self) -> GpuRenderPipelineId {
        self.id
    }

    /// Optional debug label.
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// Expected color attachment format.
    pub const fn color_format(&self) -> TextureFormat {
        self.color_format
    }
}

// ---------------------------------------------------------------------------
// Command Encoding
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum RecordedCommand {
    CopyBufferToBuffer {
        src: GpuBufferId,
        src_offset: u64,
        dst: GpuBufferId,
        dst_offset: u64,
        size: u64,
    },
    ClearBuffer {
        buffer: GpuBufferId,
        offset: u64,
        size: u64,
    },
    ComputePass {
        dispatches: Vec<ComputeDispatch>,
    },
    RenderPass {
        color_attachment: GpuTextureId,
        clear_color: Option<[f32; 4]>,
        draws: Vec<RenderDraw>,
    },
}

#[derive(Clone, Debug)]
struct ComputeDispatch {
    pipeline: GpuComputePipelineId,
    bind_groups: BTreeMap<u32, GpuBindGroupId>,
    workgroups: [u32; 3],
}

#[derive(Clone, Debug)]
struct RenderDraw {
    pipeline: GpuRenderPipelineId,
    bind_groups: BTreeMap<u32, GpuBindGroupId>,
    vertex_buffers: BTreeMap<u32, (GpuBufferId, u64, Option<u64>)>,
    vertex_count: u32,
    instance_count: u32,
    first_vertex: u32,
    first_instance: u32,
}

/// Finished, immutable command buffer ready for [`GpuQueue::submit`].
#[derive(Clone, Debug)]
pub struct GpuCommandBuffer {
    label: Option<String>,
    commands: Vec<RecordedCommand>,
}

impl GpuCommandBuffer {
    /// Optional debug label.
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// Number of top-level commands in this buffer.
    pub fn command_count(&self) -> usize {
        self.commands.len()
    }
}

/// Stateful encoder for recording GPU commands before submission.
#[derive(Debug)]
pub struct GpuCommandEncoder {
    label: Option<String>,
    limits: WebGpuLimits,
    commands: Vec<RecordedCommand>,
    finished: bool,
}

impl GpuCommandEncoder {
    fn check_open(&self) -> Result<(), WebGpuError> {
        if self.finished {
            return Err(WebGpuError::InvalidState(
                "command encoder has already been finished".into(),
            ));
        }
        if self.commands.len() >= self.limits.max_commands_per_encoder {
            return Err(WebGpuError::LimitExceeded(format!(
                "command encoder exceeded max_commands_per_encoder ({})",
                self.limits.max_commands_per_encoder
            )));
        }
        Ok(())
    }

    /// Record a buffer-to-buffer copy command.
    ///
    /// Enforces 4-byte alignment on `src_offset`, `dst_offset`, and `size`,
    /// and rejects copying a buffer onto itself.
    pub fn copy_buffer_to_buffer(
        &mut self,
        src: GpuBufferId,
        src_offset: u64,
        dst: GpuBufferId,
        dst_offset: u64,
        size: u64,
    ) -> Result<(), WebGpuError> {
        self.check_open()?;
        if src == dst {
            return Err(WebGpuError::Validation(
                "copy_buffer_to_buffer source and destination must be distinct buffers".into(),
            ));
        }
        if src_offset % 4 != 0 || dst_offset % 4 != 0 || size % 4 != 0 {
            return Err(WebGpuError::Validation(
                "copy_buffer_to_buffer offsets and size must be 4-byte aligned".into(),
            ));
        }
        src_offset.checked_add(size).ok_or_else(|| {
            WebGpuError::Validation("copy_buffer_to_buffer source range overflow".into())
        })?;
        dst_offset.checked_add(size).ok_or_else(|| {
            WebGpuError::Validation("copy_buffer_to_buffer destination range overflow".into())
        })?;
        self.commands.push(RecordedCommand::CopyBufferToBuffer {
            src,
            src_offset,
            dst,
            dst_offset,
            size,
        });
        Ok(())
    }

    /// Record a zero-fill command over `[offset, offset + size)`.
    pub fn clear_buffer(
        &mut self,
        buffer: GpuBufferId,
        offset: u64,
        size: u64,
    ) -> Result<(), WebGpuError> {
        self.check_open()?;
        if offset % 4 != 0 || size % 4 != 0 {
            return Err(WebGpuError::Validation(
                "clear_buffer offset and size must be 4-byte aligned".into(),
            ));
        }
        offset
            .checked_add(size)
            .ok_or_else(|| WebGpuError::Validation("clear_buffer range overflow".into()))?;
        self.commands.push(RecordedCommand::ClearBuffer {
            buffer,
            offset,
            size,
        });
        Ok(())
    }

    /// Begin recording a compute pass.
    pub fn begin_compute_pass(&mut self) -> Result<GpuComputePassEncoder<'_>, WebGpuError> {
        self.check_open()?;
        Ok(GpuComputePassEncoder {
            encoder: self,
            pipeline: None,
            bind_groups: BTreeMap::new(),
            dispatches: Vec::new(),
            ended: false,
        })
    }

    /// Begin recording a render pass targeting `color_attachment`.
    pub fn begin_render_pass(
        &mut self,
        color_attachment: GpuTextureId,
        clear_color: Option<[f32; 4]>,
    ) -> Result<GpuRenderPassEncoder<'_>, WebGpuError> {
        self.check_open()?;
        Ok(GpuRenderPassEncoder {
            encoder: self,
            color_attachment,
            clear_color,
            pipeline: None,
            bind_groups: BTreeMap::new(),
            vertex_buffers: BTreeMap::new(),
            draws: Vec::new(),
            ended: false,
        })
    }

    /// Finish encoding and return an immutable [`GpuCommandBuffer`].
    pub fn finish(&mut self) -> Result<GpuCommandBuffer, WebGpuError> {
        if self.finished {
            return Err(WebGpuError::InvalidState(
                "command encoder has already been finished".into(),
            ));
        }
        self.finished = true;
        Ok(GpuCommandBuffer {
            label: self.label.clone(),
            commands: std::mem::take(&mut self.commands),
        })
    }
}

/// Compute pass encoder borrowed from a [`GpuCommandEncoder`].
#[derive(Debug)]
pub struct GpuComputePassEncoder<'a> {
    encoder: &'a mut GpuCommandEncoder,
    pipeline: Option<GpuComputePipelineId>,
    bind_groups: BTreeMap<u32, GpuBindGroupId>,
    dispatches: Vec<ComputeDispatch>,
    ended: bool,
}

impl GpuComputePassEncoder<'_> {
    fn check_active(&self) -> Result<(), WebGpuError> {
        if self.ended {
            return Err(WebGpuError::InvalidState(
                "compute pass has already ended".into(),
            ));
        }
        Ok(())
    }

    /// Bind the active compute pipeline for subsequent dispatches.
    pub fn set_pipeline(&mut self, pipeline: GpuComputePipelineId) -> Result<(), WebGpuError> {
        self.check_active()?;
        self.pipeline = Some(pipeline);
        Ok(())
    }

    /// Bind a bind group at slot `index`.
    pub fn set_bind_group(&mut self, index: u32, group: GpuBindGroupId) -> Result<(), WebGpuError> {
        self.check_active()?;
        if index >= self.encoder.limits.max_bind_groups {
            return Err(WebGpuError::LimitExceeded(format!(
                "bind group index {index} exceeds max_bind_groups {}",
                self.encoder.limits.max_bind_groups
            )));
        }
        self.bind_groups.insert(index, group);
        Ok(())
    }

    /// Dispatch `(x, y, z)` compute workgroups.
    pub fn dispatch_workgroups(&mut self, x: u32, y: u32, z: u32) -> Result<(), WebGpuError> {
        self.check_active()?;
        let pipeline = self.pipeline.ok_or_else(|| {
            WebGpuError::Validation(
                "dispatch_workgroups called without a bound compute pipeline".into(),
            )
        })?;
        let max = self.encoder.limits.max_compute_workgroups_per_dimension;
        if x > max || y > max || z > max {
            return Err(WebGpuError::LimitExceeded(format!(
                "dispatch_workgroups ({x}, {y}, {z}) exceeds max_compute_workgroups_per_dimension {max}"
            )));
        }
        if self.dispatches.len() >= self.encoder.limits.max_commands_per_encoder {
            return Err(WebGpuError::LimitExceeded(
                "compute pass dispatch count limit exceeded".into(),
            ));
        }
        self.dispatches.push(ComputeDispatch {
            pipeline,
            bind_groups: self.bind_groups.clone(),
            workgroups: [x, y, z],
        });
        Ok(())
    }

    /// End the compute pass and commit its dispatches into the parent encoder.
    pub fn end(mut self) -> Result<(), WebGpuError> {
        self.check_active()?;
        self.ended = true;
        self.encoder.commands.push(RecordedCommand::ComputePass {
            dispatches: std::mem::take(&mut self.dispatches),
        });
        Ok(())
    }
}

/// Render pass encoder borrowed from a [`GpuCommandEncoder`].
#[derive(Debug)]
pub struct GpuRenderPassEncoder<'a> {
    encoder: &'a mut GpuCommandEncoder,
    color_attachment: GpuTextureId,
    clear_color: Option<[f32; 4]>,
    pipeline: Option<GpuRenderPipelineId>,
    bind_groups: BTreeMap<u32, GpuBindGroupId>,
    vertex_buffers: BTreeMap<u32, (GpuBufferId, u64, Option<u64>)>,
    draws: Vec<RenderDraw>,
    ended: bool,
}

impl GpuRenderPassEncoder<'_> {
    fn check_active(&self) -> Result<(), WebGpuError> {
        if self.ended {
            return Err(WebGpuError::InvalidState(
                "render pass has already ended".into(),
            ));
        }
        Ok(())
    }

    /// Bind the active render pipeline.
    pub fn set_pipeline(&mut self, pipeline: GpuRenderPipelineId) -> Result<(), WebGpuError> {
        self.check_active()?;
        self.pipeline = Some(pipeline);
        Ok(())
    }

    /// Bind a bind group at slot `index`.
    pub fn set_bind_group(&mut self, index: u32, group: GpuBindGroupId) -> Result<(), WebGpuError> {
        self.check_active()?;
        if index >= self.encoder.limits.max_bind_groups {
            return Err(WebGpuError::LimitExceeded(format!(
                "bind group index {index} exceeds max_bind_groups {}",
                self.encoder.limits.max_bind_groups
            )));
        }
        self.bind_groups.insert(index, group);
        Ok(())
    }

    /// Bind a vertex buffer at `slot`.
    pub fn set_vertex_buffer(
        &mut self,
        slot: u32,
        buffer: GpuBufferId,
        offset: u64,
        size: Option<u64>,
    ) -> Result<(), WebGpuError> {
        self.check_active()?;
        if offset % 4 != 0 {
            return Err(WebGpuError::Validation(
                "vertex buffer offset must be 4-byte aligned".into(),
            ));
        }
        self.vertex_buffers.insert(slot, (buffer, offset, size));
        Ok(())
    }

    /// Record a non-indexed draw call.
    pub fn draw(
        &mut self,
        vertex_count: u32,
        instance_count: u32,
        first_vertex: u32,
        first_instance: u32,
    ) -> Result<(), WebGpuError> {
        self.check_active()?;
        let pipeline = self.pipeline.ok_or_else(|| {
            WebGpuError::Validation("draw called without a bound render pipeline".into())
        })?;
        if self.draws.len() >= self.encoder.limits.max_commands_per_encoder {
            return Err(WebGpuError::LimitExceeded(
                "render pass draw count limit exceeded".into(),
            ));
        }
        self.draws.push(RenderDraw {
            pipeline,
            bind_groups: self.bind_groups.clone(),
            vertex_buffers: self.vertex_buffers.clone(),
            vertex_count,
            instance_count,
            first_vertex,
            first_instance,
        });
        Ok(())
    }

    /// End the render pass and commit its draws into the parent encoder.
    pub fn end(mut self) -> Result<(), WebGpuError> {
        self.check_active()?;
        self.ended = true;
        self.encoder.commands.push(RecordedCommand::RenderPass {
            color_attachment: self.color_attachment,
            clear_color: self.clear_color,
            draws: std::mem::take(&mut self.draws),
        });
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Instance, Adapter, Device, Queue
// ---------------------------------------------------------------------------

/// Entry point for enumerating WebGPU adapters inside the GPU process.
#[derive(Debug, Default)]
pub struct WebGpuInstance;

impl WebGpuInstance {
    /// Create a new WebGPU instance.
    pub fn new() -> Self {
        Self
    }

    /// Request a WebGPU adapter matching `choice`.
    ///
    /// Prefers a native `wgpu` adapter (Vulkan, Metal, Direct3D 12). On
    /// headless machines without a native driver, [`AdapterChoice::Any`] falls
    /// back to a deterministic software-reference adapter;
    /// [`AdapterChoice::HardwareOnly`] returns [`WebGpuError::NoAdapter`].
    pub fn request_adapter(&self, choice: AdapterChoice) -> Result<WebGpuAdapter, WebGpuError> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN | wgpu::Backends::METAL | wgpu::Backends::DX12,
            flags: wgpu::InstanceFlags::empty(),
            ..wgpu::InstanceDescriptor::default()
        });
        let hardware = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
        }));
        let native = match (hardware, choice) {
            (Ok(adapter), _)
                if adapter.get_info().device_type != wgpu::DeviceType::Cpu
                    || choice == AdapterChoice::Any =>
            {
                Some(adapter)
            }
            (_, AdapterChoice::HardwareOnly) => {
                return Err(WebGpuError::NoAdapter("no hardware WebGPU adapter".into()));
            }
            (Err(_), AdapterChoice::Any) => {
                block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::LowPower,
                    force_fallback_adapter: true,
                    compatible_surface: None,
                }))
                .ok()
            }
            (Ok(adapter), AdapterChoice::Any) => Some(adapter),
        };

        if let Some(adapter) = native {
            let details = adapter.get_info();
            let info = AdapterInfo {
                backend: backend_name(details.backend),
                name: details.name.clone(),
                software: details.device_type == wgpu::DeviceType::Cpu,
            };
            let native_limits = adapter.limits();
            let mut limits = WebGpuLimits::default();
            limits.max_buffer_size = limits.max_buffer_size.min(native_limits.max_buffer_size);
            limits.max_texture_dimension_2d = limits
                .max_texture_dimension_2d
                .min(native_limits.max_texture_dimension_2d);
            limits.max_bind_groups = limits.max_bind_groups.min(native_limits.max_bind_groups);
            limits.max_compute_workgroup_size_x = limits
                .max_compute_workgroup_size_x
                .min(native_limits.max_compute_workgroup_size_x);
            limits.max_compute_workgroup_size_y = limits
                .max_compute_workgroup_size_y
                .min(native_limits.max_compute_workgroup_size_y);
            limits.max_compute_workgroup_size_z = limits
                .max_compute_workgroup_size_z
                .min(native_limits.max_compute_workgroup_size_z);
            limits.max_compute_invocations_per_workgroup = limits
                .max_compute_invocations_per_workgroup
                .min(native_limits.max_compute_invocations_per_workgroup);
            limits.max_compute_workgroups_per_dimension = limits
                .max_compute_workgroups_per_dimension
                .min(native_limits.max_compute_workgroups_per_dimension);
            return Ok(WebGpuAdapter {
                info,
                limits,
                native: Some(adapter),
            });
        }

        Ok(WebGpuAdapter {
            info: AdapterInfo {
                backend: "software-reference",
                name: "Rustic Reference WebGPU".into(),
                software: true,
            },
            limits: WebGpuLimits::default(),
            native: None,
        })
    }
}

/// An enumerated WebGPU adapter capable of opening a [`WebGpuDevice`].
pub struct WebGpuAdapter {
    info: AdapterInfo,
    limits: WebGpuLimits,
    native: Option<wgpu::Adapter>,
}

impl fmt::Debug for WebGpuAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebGpuAdapter")
            .field("info", &self.info)
            .field("limits", &self.limits)
            .field("has_native", &self.native.is_some())
            .finish()
    }
}

impl WebGpuAdapter {
    /// Adapter identification metadata.
    pub fn info(&self) -> &AdapterInfo {
        &self.info
    }

    /// Supported limits for this adapter.
    pub const fn limits(&self) -> WebGpuLimits {
        self.limits
    }

    /// Preferred swap-chain / canvas texture format.
    pub const fn preferred_canvas_format(&self) -> TextureFormat {
        TextureFormat::Bgra8Unorm
    }

    /// Open a logical [`WebGpuDevice`] with optional tighter `limits`.
    pub fn request_device(
        &self,
        limits: Option<WebGpuLimits>,
    ) -> Result<WebGpuDevice, WebGpuError> {
        let effective = limits.unwrap_or(self.limits);
        if effective.max_buffer_size > self.limits.max_buffer_size
            || effective.max_texture_dimension_2d > self.limits.max_texture_dimension_2d
            || effective.max_bind_groups > self.limits.max_bind_groups
            || effective.max_compute_invocations_per_workgroup
                > self.limits.max_compute_invocations_per_workgroup
        {
            return Err(WebGpuError::LimitExceeded(
                "requested device limits exceed adapter capabilities".into(),
            ));
        }

        let lost = Arc::new(AtomicBool::new(false));
        let native_device = if let Some(adapter) = &self.native {
            match block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("rustic webgpu"),
                required_features: wgpu::Features::empty(),
                required_limits: adapter.limits(),
                memory_hints: wgpu::MemoryHints::MemoryUsage,
                trace: wgpu::Trace::Off,
            })) {
                Ok((device, _queue)) => {
                    let flag = Arc::clone(&lost);
                    device.set_device_lost_callback(move |_, _| flag.store(true, Ordering::SeqCst));
                    device.on_uncaptured_error(Box::new(|_| {}));
                    Some(device)
                }
                Err(_) => None,
            }
        } else {
            None
        };

        Ok(WebGpuDevice {
            info: self.info.clone(),
            limits: effective,
            native_device,
            lost,
            next_id: 1,
            allocated_bytes: 0,
            buffers: BTreeMap::new(),
            textures: BTreeMap::new(),
            shader_modules: BTreeMap::new(),
            bind_group_layouts: BTreeMap::new(),
            bind_groups: BTreeMap::new(),
            compute_pipelines: BTreeMap::new(),
            render_pipelines: BTreeMap::new(),
            error_scopes: Vec::new(),
            submitted_passes: 0,
        })
    }
}

#[derive(Debug)]
struct ErrorScope {
    filter: WebGpuErrorFilter,
    captured: Option<WebGpuError>,
}

/// Logical WebGPU device managing resources, validation, error scopes, and queues.
pub struct WebGpuDevice {
    info: AdapterInfo,
    limits: WebGpuLimits,
    native_device: Option<wgpu::Device>,
    lost: Arc<AtomicBool>,
    next_id: u64,
    allocated_bytes: u64,
    buffers: BTreeMap<GpuBufferId, GpuBuffer>,
    textures: BTreeMap<GpuTextureId, GpuTexture>,
    shader_modules: BTreeMap<GpuShaderModuleId, GpuShaderModule>,
    bind_group_layouts: BTreeMap<GpuBindGroupLayoutId, GpuBindGroupLayout>,
    bind_groups: BTreeMap<GpuBindGroupId, GpuBindGroup>,
    compute_pipelines: BTreeMap<GpuComputePipelineId, GpuComputePipeline>,
    render_pipelines: BTreeMap<GpuRenderPipelineId, GpuRenderPipeline>,
    error_scopes: Vec<ErrorScope>,
    submitted_passes: u64,
}

impl fmt::Debug for WebGpuDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebGpuDevice")
            .field("info", &self.info)
            .field("limits", &self.limits)
            .field("allocated_bytes", &self.allocated_bytes)
            .field("lost", &self.is_lost())
            .finish_non_exhaustive()
    }
}

impl WebGpuDevice {
    /// Adapter info for this device.
    pub fn info(&self) -> &AdapterInfo {
        &self.info
    }

    /// Active device limits.
    pub const fn limits(&self) -> WebGpuLimits {
        self.limits
    }

    /// Total bytes currently accounted to live buffers and textures.
    pub const fn allocated_bytes(&self) -> u64 {
        self.allocated_bytes
    }

    /// Number of compute and render passes executed via [`GpuQueue::submit`].
    pub const fn submitted_passes(&self) -> u64 {
        self.submitted_passes
    }

    /// Whether the device has been lost or destroyed.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    /// Mark the device as lost (simulating a driver reset or `device.destroy()`).
    pub fn lose_device(&mut self) {
        if let Some(device) = &self.native_device {
            device.destroy();
        }
        self.lost.store(true, Ordering::SeqCst);
    }

    /// Push a WebGPU error scope onto the device's scope stack.
    pub fn push_error_scope(&mut self, filter: WebGpuErrorFilter) -> Result<(), WebGpuError> {
        if self.error_scopes.len() >= self.limits.max_error_scope_depth {
            return Err(WebGpuError::LimitExceeded(format!(
                "error scope depth exceeds limit {}",
                self.limits.max_error_scope_depth
            )));
        }
        self.error_scopes.push(ErrorScope {
            filter,
            captured: None,
        });
        Ok(())
    }

    /// Pop the innermost error scope and return its first captured error, if any.
    pub fn pop_error_scope(&mut self) -> Result<Option<WebGpuError>, WebGpuError> {
        let scope = self.error_scopes.pop().ok_or_else(|| {
            WebGpuError::InvalidState("pop_error_scope called with no active error scope".into())
        })?;
        Ok(scope.captured)
    }

    fn record_error(&mut self, err: WebGpuError) -> WebGpuError {
        for scope in self.error_scopes.iter_mut().rev() {
            if err.matches_filter(scope.filter) {
                if scope.captured.is_none() {
                    scope.captured = Some(err.clone());
                }
                break;
            }
        }
        err
    }

    fn check_alive(&mut self) -> Result<(), WebGpuError> {
        if self.is_lost() {
            return Err(WebGpuError::DeviceLost);
        }
        Ok(())
    }

    fn alloc_id(&mut self) -> Result<u64, WebGpuError> {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| WebGpuError::Internal("resource ID counter exhausted".into()))?;
        Ok(id)
    }

    fn reserve_bytes(&self, bytes: u64) -> Result<u64, WebGpuError> {
        let next = self.allocated_bytes.checked_add(bytes).ok_or_else(|| {
            WebGpuError::OutOfMemory("device allocated_bytes arithmetic overflow".into())
        })?;
        if next > self.limits.max_total_allocated_bytes {
            return Err(WebGpuError::OutOfMemory(format!(
                "allocation of {bytes} bytes would exceed max_total_allocated_bytes ({})",
                self.limits.max_total_allocated_bytes
            )));
        }
        Ok(next)
    }

    /// Create a validated [`GpuBuffer`].
    ///
    /// Failure is atomic: on any validation or budget error, `allocated_bytes`
    /// and existing resources are unchanged.
    pub fn create_buffer(&mut self, desc: &BufferDescriptor) -> Result<GpuBufferId, WebGpuError> {
        self.check_alive()?;
        if let Err(err) = desc.usage.validate() {
            return Err(self.record_error(err));
        }
        if desc.size > self.limits.max_buffer_size {
            let err = WebGpuError::LimitExceeded(format!(
                "buffer size {} exceeds max_buffer_size {}",
                desc.size, self.limits.max_buffer_size
            ));
            return Err(self.record_error(err));
        }
        if desc.mapped_at_creation && desc.size % 4 != 0 {
            let err = WebGpuError::Validation(
                "mapped_at_creation buffer size must be a multiple of 4".into(),
            );
            return Err(self.record_error(err));
        }
        let next_total = match self.reserve_bytes(desc.size) {
            Ok(total) => total,
            Err(err) => return Err(self.record_error(err)),
        };
        let shadow_len = usize::try_from(desc.size).map_err(|_| {
            self.record_error(WebGpuError::OutOfMemory(
                "buffer size exceeds host address space".into(),
            ))
        })?;
        let mut shadow = Vec::new();
        shadow.try_reserve_exact(shadow_len).map_err(|_| {
            self.record_error(WebGpuError::OutOfMemory(
                "host memory allocation failed for buffer".into(),
            ))
        })?;
        shadow.resize(shadow_len, 0);

        let id = GpuBufferId(self.alloc_id()?);
        self.allocated_bytes = next_total;
        self.buffers.insert(
            id,
            GpuBuffer {
                id,
                label: desc.label.clone(),
                size: desc.size,
                usage: desc.usage,
                map_state: if desc.mapped_at_creation {
                    BufferMapState::Mapped(MapMode::Write)
                } else {
                    BufferMapState::Unmapped
                },
                destroyed: false,
                shadow,
            },
        );
        Ok(id)
    }

    /// Borrow metadata for a buffer by ID.
    pub fn buffer(&self, id: GpuBufferId) -> Option<&GpuBuffer> {
        self.buffers.get(&id)
    }

    /// Map a buffer for CPU read or write access.
    pub fn map_buffer(&mut self, id: GpuBufferId, mode: MapMode) -> Result<(), WebGpuError> {
        self.check_alive()?;
        let res = (|| {
            let buf = self
                .buffers
                .get_mut(&id)
                .ok_or_else(|| WebGpuError::Validation("unknown buffer ID".into()))?;
            if buf.destroyed {
                return Err(WebGpuError::InvalidState(
                    "cannot map a destroyed buffer".into(),
                ));
            }
            if buf.map_state != BufferMapState::Unmapped {
                return Err(WebGpuError::InvalidState("buffer is already mapped".into()));
            }
            let required = match mode {
                MapMode::Read => BufferUsage::MAP_READ,
                MapMode::Write => BufferUsage::MAP_WRITE,
            };
            if !buf.usage.contains(required) {
                return Err(WebGpuError::Validation(format!(
                    "buffer does not have required {:?} usage",
                    mode
                )));
            }
            buf.map_state = BufferMapState::Mapped(mode);
            Ok(())
        })();
        res.map_err(|err| self.record_error(err))
    }

    /// Read bytes from a currently mapped buffer slice `[offset, offset + size)`.
    pub fn get_mapped_range(
        &self,
        id: GpuBufferId,
        offset: u64,
        size: Option<u64>,
    ) -> Result<&[u8], WebGpuError> {
        if self.is_lost() {
            return Err(WebGpuError::DeviceLost);
        }
        let buf = self
            .buffers
            .get(&id)
            .ok_or_else(|| WebGpuError::Validation("unknown buffer ID".into()))?;
        if buf.destroyed {
            return Err(WebGpuError::InvalidState("buffer is destroyed".into()));
        }
        if !matches!(buf.map_state, BufferMapState::Mapped(_)) {
            return Err(WebGpuError::InvalidState("buffer is not mapped".into()));
        }
        if offset % 8 != 0 {
            return Err(WebGpuError::Validation(
                "get_mapped_range offset must be 8-byte aligned".into(),
            ));
        }
        let len = match size {
            Some(s) => s,
            None => buf.size.checked_sub(offset).ok_or_else(|| {
                WebGpuError::Validation("mapped range offset out of bounds".into())
            })?,
        };
        if len % 4 != 0 {
            return Err(WebGpuError::Validation(
                "get_mapped_range size must be 4-byte aligned".into(),
            ));
        }
        let end = offset
            .checked_add(len)
            .ok_or_else(|| WebGpuError::Validation("mapped range overflow".into()))?;
        if end > buf.size {
            return Err(WebGpuError::Validation(
                "mapped range exceeds buffer size".into(),
            ));
        }
        let start_idx = usize::try_from(offset)
            .map_err(|_| WebGpuError::Validation("offset overflow".into()))?;
        let end_idx = usize::try_from(end)
            .map_err(|_| WebGpuError::Validation("end offset overflow".into()))?;
        Ok(&buf.shadow[start_idx..end_idx])
    }

    /// Mutably borrow bytes from a buffer mapped for writing.
    pub fn get_mapped_range_mut(
        &mut self,
        id: GpuBufferId,
        offset: u64,
        size: Option<u64>,
    ) -> Result<&mut [u8], WebGpuError> {
        self.check_alive()?;
        let buf = self
            .buffers
            .get_mut(&id)
            .ok_or_else(|| WebGpuError::Validation("unknown buffer ID".into()))?;
        if buf.destroyed {
            return Err(WebGpuError::InvalidState("buffer is destroyed".into()));
        }
        if buf.map_state != BufferMapState::Mapped(MapMode::Write) {
            return Err(WebGpuError::InvalidState(
                "buffer is not mapped for writing".into(),
            ));
        }
        if offset % 8 != 0 {
            return Err(WebGpuError::Validation(
                "get_mapped_range_mut offset must be 8-byte aligned".into(),
            ));
        }
        let len = match size {
            Some(s) => s,
            None => buf.size.checked_sub(offset).ok_or_else(|| {
                WebGpuError::Validation("mapped range offset out of bounds".into())
            })?,
        };
        if len % 4 != 0 {
            return Err(WebGpuError::Validation(
                "get_mapped_range_mut size must be 4-byte aligned".into(),
            ));
        }
        let end = offset
            .checked_add(len)
            .ok_or_else(|| WebGpuError::Validation("mapped range overflow".into()))?;
        if end > buf.size {
            return Err(WebGpuError::Validation(
                "mapped range exceeds buffer size".into(),
            ));
        }
        let start_idx = usize::try_from(offset)
            .map_err(|_| WebGpuError::Validation("offset overflow".into()))?;
        let end_idx = usize::try_from(end)
            .map_err(|_| WebGpuError::Validation("end offset overflow".into()))?;
        Ok(&mut buf.shadow[start_idx..end_idx])
    }

    /// Unmap a mapped buffer so it may be used by GPU commands.
    pub fn unmap_buffer(&mut self, id: GpuBufferId) -> Result<(), WebGpuError> {
        self.check_alive()?;
        let res = (|| {
            let buf = self
                .buffers
                .get_mut(&id)
                .ok_or_else(|| WebGpuError::Validation("unknown buffer ID".into()))?;
            if buf.destroyed {
                return Err(WebGpuError::InvalidState("buffer is destroyed".into()));
            }
            buf.map_state = BufferMapState::Unmapped;
            Ok(())
        })();
        res.map_err(|err| self.record_error(err))
    }

    /// Destroy a buffer and reclaim its accounted bytes.
    pub fn destroy_buffer(&mut self, id: GpuBufferId) -> Result<(), WebGpuError> {
        let Some(buf) = self.buffers.get_mut(&id) else {
            return Err(self.record_error(WebGpuError::Validation("unknown buffer ID".into())));
        };
        if !buf.destroyed {
            let reclaimed = buf.size;
            buf.destroyed = true;
            buf.map_state = BufferMapState::Unmapped;
            buf.shadow.clear();
            buf.shadow.shrink_to_fit();
            self.allocated_bytes = self.allocated_bytes.saturating_sub(reclaimed);
        }
        Ok(())
    }

    /// Create a validated [`GpuTexture`].
    pub fn create_texture(
        &mut self,
        desc: &TextureDescriptor,
    ) -> Result<GpuTextureId, WebGpuError> {
        self.check_alive()?;
        if let Err(err) = desc.usage.validate() {
            return Err(self.record_error(err));
        }
        if desc.width == 0 || desc.height == 0 || desc.depth_or_array_layers == 0 {
            return Err(self.record_error(WebGpuError::Validation(
                "texture dimensions must be at least 1".into(),
            )));
        }
        if desc.width > self.limits.max_texture_dimension_2d
            || desc.height > self.limits.max_texture_dimension_2d
        {
            return Err(self.record_error(WebGpuError::LimitExceeded(format!(
                "texture dimensions {}x{} exceed max_texture_dimension_2d {}",
                desc.width, desc.height, self.limits.max_texture_dimension_2d
            ))));
        }
        if desc.depth_or_array_layers > self.limits.max_texture_array_layers {
            return Err(self.record_error(WebGpuError::LimitExceeded(format!(
                "texture array layers {} exceed limit {}",
                desc.depth_or_array_layers, self.limits.max_texture_array_layers
            ))));
        }
        let max_dim = desc.width.max(desc.height);
        let max_mips = 32u32.saturating_sub(max_dim.leading_zeros());
        if desc.mip_level_count == 0 || desc.mip_level_count > max_mips {
            return Err(self.record_error(WebGpuError::Validation(format!(
                "invalid mip_level_count {} for {}x{} texture (max {max_mips})",
                desc.mip_level_count, desc.width, desc.height
            ))));
        }

        let tracked_bytes = u64::from(desc.width)
            .checked_mul(u64::from(desc.height))
            .and_then(|px| px.checked_mul(u64::from(desc.depth_or_array_layers)))
            .and_then(|px| px.checked_mul(desc.format.bytes_per_pixel()))
            .ok_or_else(|| {
                self.record_error(WebGpuError::OutOfMemory(
                    "texture byte size arithmetic overflow".into(),
                ))
            })?;
        let next_total = match self.reserve_bytes(tracked_bytes) {
            Ok(total) => total,
            Err(err) => return Err(self.record_error(err)),
        };

        let id = GpuTextureId(self.alloc_id()?);
        self.allocated_bytes = next_total;
        self.textures.insert(
            id,
            GpuTexture {
                id,
                label: desc.label.clone(),
                width: desc.width,
                height: desc.height,
                depth_or_array_layers: desc.depth_or_array_layers,
                mip_level_count: desc.mip_level_count,
                format: desc.format,
                usage: desc.usage,
                tracked_bytes,
                destroyed: false,
            },
        );
        Ok(id)
    }

    /// Borrow metadata for a texture by ID.
    pub fn texture(&self, id: GpuTextureId) -> Option<&GpuTexture> {
        self.textures.get(&id)
    }

    /// Destroy a texture and reclaim its accounted bytes.
    pub fn destroy_texture(&mut self, id: GpuTextureId) -> Result<(), WebGpuError> {
        let Some(tex) = self.textures.get_mut(&id) else {
            return Err(self.record_error(WebGpuError::Validation("unknown texture ID".into())));
        };
        if !tex.destroyed {
            let reclaimed = tex.tracked_bytes;
            tex.destroyed = true;
            self.allocated_bytes = self.allocated_bytes.saturating_sub(reclaimed);
        }
        Ok(())
    }

    /// Validate and compile a WGSL shader module.
    ///
    /// Always runs [`validate_wgsl_module`]. When a native `wgpu::Device` is
    /// present, also compiles through `wgpu::Device::create_shader_module`
    /// inside `wgpu::ErrorFilter::Validation` so invalid WGSL is returned as
    /// [`WebGpuError::ShaderValidation`] without panicking.
    pub fn create_shader_module(
        &mut self,
        desc: &ShaderModuleDescriptor,
    ) -> Result<GpuShaderModuleId, WebGpuError> {
        self.check_alive()?;
        let validation = match validate_wgsl_module(&desc.code, &self.limits) {
            Ok(info) => info,
            Err(err) => return Err(self.record_error(err)),
        };

        if let Some(device) = &self.native_device {
            device.push_error_scope(wgpu::ErrorFilter::Validation);
            let _module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: desc.label.as_deref(),
                source: wgpu::ShaderSource::Wgsl(desc.code.as_str().into()),
            });
            if let Some(error) = block_on(device.pop_error_scope()) {
                let err = WebGpuError::ShaderValidation(describe(&error));
                return Err(self.record_error(err));
            }
        }

        let id = GpuShaderModuleId(self.alloc_id()?);
        self.shader_modules.insert(
            id,
            GpuShaderModule {
                id,
                label: desc.label.clone(),
                validation,
            },
        );
        Ok(id)
    }

    /// Borrow metadata for a shader module by ID.
    pub fn shader_module(&self, id: GpuShaderModuleId) -> Option<&GpuShaderModule> {
        self.shader_modules.get(&id)
    }

    /// Create a validated [`GpuBindGroupLayout`].
    pub fn create_bind_group_layout(
        &mut self,
        desc: &BindGroupLayoutDescriptor,
    ) -> Result<GpuBindGroupLayoutId, WebGpuError> {
        self.check_alive()?;
        if desc.entries.len() > self.limits.max_bindings_per_bind_group as usize {
            return Err(self.record_error(WebGpuError::LimitExceeded(format!(
                "bind group layout entry count {} exceeds limit {}",
                desc.entries.len(),
                self.limits.max_bindings_per_bind_group
            ))));
        }
        let mut seen = Vec::with_capacity(desc.entries.len());
        for entry in &desc.entries {
            if let Err(err) = entry.visibility.validate() {
                return Err(self.record_error(err));
            }
            if seen.contains(&entry.binding) {
                return Err(self.record_error(WebGpuError::Validation(format!(
                    "duplicate binding index {} in bind group layout",
                    entry.binding
                ))));
            }
            seen.push(entry.binding);
        }
        let id = GpuBindGroupLayoutId(self.alloc_id()?);
        self.bind_group_layouts.insert(
            id,
            GpuBindGroupLayout {
                id,
                label: desc.label.clone(),
                entries: desc.entries.clone(),
            },
        );
        Ok(id)
    }

    /// Create a validated [`GpuBindGroup`].
    pub fn create_bind_group(
        &mut self,
        desc: &BindGroupDescriptor,
    ) -> Result<GpuBindGroupId, WebGpuError> {
        self.check_alive()?;
        let layout_entries = match self.bind_group_layouts.get(&desc.layout) {
            Some(layout) => layout.entries.clone(),
            None => {
                return Err(self.record_error(WebGpuError::Validation(
                    "unknown bind group layout ID".into(),
                )));
            }
        };
        if desc.entries.len() != layout_entries.len() {
            return Err(self.record_error(WebGpuError::Validation(
                "bind group entry count does not match layout".into(),
            )));
        }
        for entry in &desc.entries {
            let Some(layout_entry) = layout_entries.iter().find(|e| e.binding == entry.binding)
            else {
                return Err(self.record_error(WebGpuError::Validation(format!(
                    "binding {} not declared in bind group layout",
                    entry.binding
                ))));
            };
            match (layout_entry.ty, entry.resource) {
                (
                    BindingType::UniformBuffer,
                    BindingResource::Buffer {
                        buffer,
                        offset,
                        size,
                    },
                ) => {
                    if let Err(err) =
                        self.validate_buffer_binding(buffer, offset, size, BufferUsage::UNIFORM)
                    {
                        return Err(self.record_error(err));
                    }
                }
                (
                    BindingType::StorageBuffer { .. },
                    BindingResource::Buffer {
                        buffer,
                        offset,
                        size,
                    },
                ) => {
                    if let Err(err) =
                        self.validate_buffer_binding(buffer, offset, size, BufferUsage::STORAGE)
                    {
                        return Err(self.record_error(err));
                    }
                }
                (BindingType::SampledTexture, BindingResource::Texture(tex_id)) => {
                    if let Err(err) =
                        self.validate_texture_binding(tex_id, TextureUsage::TEXTURE_BINDING)
                    {
                        return Err(self.record_error(err));
                    }
                }
                (BindingType::StorageTexture, BindingResource::Texture(tex_id)) => {
                    if let Err(err) =
                        self.validate_texture_binding(tex_id, TextureUsage::STORAGE_BINDING)
                    {
                        return Err(self.record_error(err));
                    }
                }
                _ => {
                    return Err(self.record_error(WebGpuError::Validation(format!(
                        "binding {} resource type does not match layout",
                        entry.binding
                    ))));
                }
            }
        }
        let id = GpuBindGroupId(self.alloc_id()?);
        self.bind_groups.insert(
            id,
            GpuBindGroup {
                id,
                label: desc.label.clone(),
                layout: desc.layout,
                entries: desc.entries.clone(),
            },
        );
        Ok(id)
    }

    fn validate_buffer_binding(
        &self,
        id: GpuBufferId,
        offset: u64,
        size: Option<u64>,
        required_usage: BufferUsage,
    ) -> Result<(), WebGpuError> {
        let buf = self
            .buffers
            .get(&id)
            .ok_or_else(|| WebGpuError::Validation("unknown buffer in bind group".into()))?;
        if buf.destroyed {
            return Err(WebGpuError::InvalidState(
                "cannot bind a destroyed buffer".into(),
            ));
        }
        if !buf.usage.contains(required_usage) {
            return Err(WebGpuError::Validation(
                "bound buffer lacks required UNIFORM/STORAGE usage".into(),
            ));
        }
        let len = match size {
            Some(s) => s,
            None => buf
                .size
                .checked_sub(offset)
                .ok_or_else(|| WebGpuError::Validation("binding offset out of bounds".into()))?,
        };
        if len == 0 {
            return Err(WebGpuError::Validation(
                "buffer binding size must be non-zero".into(),
            ));
        }
        let end = offset
            .checked_add(len)
            .ok_or_else(|| WebGpuError::Validation("buffer binding range overflow".into()))?;
        if end > buf.size {
            return Err(WebGpuError::Validation(
                "buffer binding range exceeds buffer size".into(),
            ));
        }
        Ok(())
    }

    fn validate_texture_binding(
        &self,
        id: GpuTextureId,
        required_usage: TextureUsage,
    ) -> Result<(), WebGpuError> {
        let tex = self
            .textures
            .get(&id)
            .ok_or_else(|| WebGpuError::Validation("unknown texture in bind group".into()))?;
        if tex.destroyed {
            return Err(WebGpuError::InvalidState(
                "cannot bind a destroyed texture".into(),
            ));
        }
        if !tex.usage.contains(required_usage) {
            return Err(WebGpuError::Validation(
                "bound texture lacks required usage".into(),
            ));
        }
        Ok(())
    }

    /// Create a validated [`GpuComputePipeline`].
    pub fn create_compute_pipeline(
        &mut self,
        desc: &ComputePipelineDescriptor,
    ) -> Result<GpuComputePipelineId, WebGpuError> {
        self.check_alive()?;
        if desc.bind_group_layouts.len() > self.limits.max_bind_groups as usize {
            return Err(self.record_error(WebGpuError::LimitExceeded(
                "compute pipeline bind group layout count exceeds max_bind_groups".into(),
            )));
        }
        for &layout_id in &desc.bind_group_layouts {
            if !self.bind_group_layouts.contains_key(&layout_id) {
                return Err(self.record_error(WebGpuError::Validation(
                    "unknown bind group layout in compute pipeline".into(),
                )));
            }
        }
        let workgroup_size = match self.shader_modules.get(&desc.module) {
            Some(module) => match module.entry_point(&desc.entry_point, WgslStage::Compute) {
                Some(ep) => ep.workgroup_size.unwrap_or([1, 1, 1]),
                None => {
                    return Err(self.record_error(WebGpuError::Validation(format!(
                        "@compute entry point '{}' not found in shader module",
                        desc.entry_point
                    ))));
                }
            },
            None => {
                return Err(self.record_error(WebGpuError::Validation(
                    "unknown shader module in compute pipeline".into(),
                )));
            }
        };
        let id = GpuComputePipelineId(self.alloc_id()?);
        self.compute_pipelines.insert(
            id,
            GpuComputePipeline {
                id,
                label: desc.label.clone(),
                bind_group_layouts: desc.bind_group_layouts.clone(),
                module: desc.module,
                entry_point: desc.entry_point.clone(),
                workgroup_size,
            },
        );
        Ok(id)
    }

    /// Create a validated [`GpuRenderPipeline`].
    pub fn create_render_pipeline(
        &mut self,
        desc: &RenderPipelineDescriptor,
    ) -> Result<GpuRenderPipelineId, WebGpuError> {
        self.check_alive()?;
        if desc.bind_group_layouts.len() > self.limits.max_bind_groups as usize {
            return Err(self.record_error(WebGpuError::LimitExceeded(
                "render pipeline bind group layout count exceeds max_bind_groups".into(),
            )));
        }
        for &layout_id in &desc.bind_group_layouts {
            if !self.bind_group_layouts.contains_key(&layout_id) {
                return Err(self.record_error(WebGpuError::Validation(
                    "unknown bind group layout in render pipeline".into(),
                )));
            }
        }
        let has_vertex = self
            .shader_modules
            .get(&desc.vertex_module)
            .is_some_and(|m| {
                m.entry_point(&desc.vertex_entry_point, WgslStage::Vertex)
                    .is_some()
            });
        if !has_vertex {
            return Err(self.record_error(WebGpuError::Validation(format!(
                "@vertex entry point '{}' not found in shader module",
                desc.vertex_entry_point
            ))));
        }
        if let Some(frag_mod) = desc.fragment_module {
            let frag_ep = desc.fragment_entry_point.as_deref().unwrap_or("");
            let has_frag = self
                .shader_modules
                .get(&frag_mod)
                .is_some_and(|m| m.entry_point(frag_ep, WgslStage::Fragment).is_some());
            if !has_frag {
                return Err(self.record_error(WebGpuError::Validation(format!(
                    "@fragment entry point '{frag_ep}' not found in shader module"
                ))));
            }
        }
        let id = GpuRenderPipelineId(self.alloc_id()?);
        self.render_pipelines.insert(
            id,
            GpuRenderPipeline {
                id,
                label: desc.label.clone(),
                bind_group_layouts: desc.bind_group_layouts.clone(),
                color_format: desc.color_format,
            },
        );
        Ok(id)
    }

    /// Create a new [`GpuCommandEncoder`] for recording commands.
    pub fn create_command_encoder(
        &mut self,
        label: Option<&str>,
    ) -> Result<GpuCommandEncoder, WebGpuError> {
        self.check_alive()?;
        Ok(GpuCommandEncoder {
            label: label.map(ToOwned::to_owned),
            limits: self.limits,
            commands: Vec::new(),
            finished: false,
        })
    }

    /// Borrow the device's [`GpuQueue`] for `write_buffer` and `submit`.
    pub fn queue(&mut self) -> GpuQueue<'_> {
        GpuQueue { device: self }
    }

    fn validate_command(&self, cmd: &RecordedCommand) -> Result<(), WebGpuError> {
        match cmd {
            RecordedCommand::CopyBufferToBuffer {
                src,
                src_offset,
                dst,
                dst_offset,
                size,
            } => {
                let s = self
                    .buffers
                    .get(src)
                    .ok_or_else(|| WebGpuError::Validation("unknown copy source buffer".into()))?;
                let d = self.buffers.get(dst).ok_or_else(|| {
                    WebGpuError::Validation("unknown copy destination buffer".into())
                })?;
                if s.destroyed || d.destroyed {
                    return Err(WebGpuError::InvalidState(
                        "copy_buffer_to_buffer references a destroyed buffer".into(),
                    ));
                }
                if s.map_state != BufferMapState::Unmapped
                    || d.map_state != BufferMapState::Unmapped
                {
                    return Err(WebGpuError::InvalidState(
                        "copy_buffer_to_buffer requires unmapped buffers".into(),
                    ));
                }
                if !s.usage.contains(BufferUsage::COPY_SRC) {
                    return Err(WebGpuError::Validation(
                        "source buffer lacks COPY_SRC usage".into(),
                    ));
                }
                if !d.usage.contains(BufferUsage::COPY_DST) {
                    return Err(WebGpuError::Validation(
                        "destination buffer lacks COPY_DST usage".into(),
                    ));
                }
                let src_end = src_offset
                    .checked_add(*size)
                    .ok_or_else(|| WebGpuError::Validation("source range overflow".into()))?;
                let dst_end = dst_offset
                    .checked_add(*size)
                    .ok_or_else(|| WebGpuError::Validation("destination range overflow".into()))?;
                if src_end > s.size || dst_end > d.size {
                    return Err(WebGpuError::Validation(
                        "copy_buffer_to_buffer range exceeds buffer size".into(),
                    ));
                }
            }
            RecordedCommand::ClearBuffer {
                buffer,
                offset,
                size,
            } => {
                let b = self
                    .buffers
                    .get(buffer)
                    .ok_or_else(|| WebGpuError::Validation("unknown clear buffer".into()))?;
                if b.destroyed {
                    return Err(WebGpuError::InvalidState(
                        "clear_buffer references a destroyed buffer".into(),
                    ));
                }
                if b.map_state != BufferMapState::Unmapped {
                    return Err(WebGpuError::InvalidState(
                        "clear_buffer requires an unmapped buffer".into(),
                    ));
                }
                if !b.usage.contains(BufferUsage::COPY_DST) {
                    return Err(WebGpuError::Validation(
                        "clear_buffer target lacks COPY_DST usage".into(),
                    ));
                }
                let end = offset
                    .checked_add(*size)
                    .ok_or_else(|| WebGpuError::Validation("clear_buffer overflow".into()))?;
                if end > b.size {
                    return Err(WebGpuError::Validation(
                        "clear_buffer range exceeds buffer size".into(),
                    ));
                }
            }
            RecordedCommand::ComputePass { dispatches } => {
                let max_wg = self.limits.max_compute_workgroups_per_dimension;
                for dispatch in dispatches {
                    if dispatch.workgroups.iter().any(|&dim| dim > max_wg) {
                        return Err(WebGpuError::LimitExceeded(format!(
                            "dispatch workgroups {:?} exceed limit {max_wg}",
                            dispatch.workgroups
                        )));
                    }
                    let pipeline =
                        self.compute_pipelines
                            .get(&dispatch.pipeline)
                            .ok_or_else(|| {
                                WebGpuError::Validation("unknown compute pipeline in pass".into())
                            })?;
                    for (slot, expected_layout) in pipeline.bind_group_layouts.iter().enumerate() {
                        let slot_u32 = u32::try_from(slot).unwrap_or(u32::MAX);
                        let Some(group_id) = dispatch.bind_groups.get(&slot_u32) else {
                            return Err(WebGpuError::Validation(format!(
                                "compute pass missing required bind group at slot {slot}"
                            )));
                        };
                        let group = self.bind_groups.get(group_id).ok_or_else(|| {
                            WebGpuError::Validation("unknown bind group in compute pass".into())
                        })?;
                        if group.layout != *expected_layout {
                            return Err(WebGpuError::Validation(format!(
                                "bind group at slot {slot} layout mismatch"
                            )));
                        }
                    }
                }
            }
            RecordedCommand::RenderPass {
                color_attachment,
                clear_color,
                draws,
            } => {
                if let Some(rgba) = clear_color {
                    if rgba.iter().any(|c| !c.is_finite()) {
                        return Err(WebGpuError::Validation(
                            "render pass clear_color components must be finite".into(),
                        ));
                    }
                }
                let tex = self.textures.get(color_attachment).ok_or_else(|| {
                    WebGpuError::Validation("unknown color attachment texture".into())
                })?;
                if tex.destroyed {
                    return Err(WebGpuError::InvalidState(
                        "render pass color attachment is destroyed".into(),
                    ));
                }
                if !tex.usage.contains(TextureUsage::RENDER_ATTACHMENT) {
                    return Err(WebGpuError::Validation(
                        "color attachment lacks RENDER_ATTACHMENT usage".into(),
                    ));
                }
                for draw in draws {
                    draw.first_vertex
                        .checked_add(draw.vertex_count)
                        .ok_or_else(|| {
                            WebGpuError::Validation("render pass draw vertex range overflow".into())
                        })?;
                    draw.first_instance
                        .checked_add(draw.instance_count)
                        .ok_or_else(|| {
                            WebGpuError::Validation(
                                "render pass draw instance range overflow".into(),
                            )
                        })?;
                    let pipeline = self.render_pipelines.get(&draw.pipeline).ok_or_else(|| {
                        WebGpuError::Validation("unknown render pipeline in pass".into())
                    })?;
                    if pipeline.color_format != tex.format {
                        return Err(WebGpuError::Validation(
                            "render pipeline color_format does not match attachment format".into(),
                        ));
                    }
                    for (slot, expected_layout) in pipeline.bind_group_layouts.iter().enumerate() {
                        let slot_u32 = u32::try_from(slot).unwrap_or(u32::MAX);
                        let Some(group_id) = draw.bind_groups.get(&slot_u32) else {
                            return Err(WebGpuError::Validation(format!(
                                "render pass missing required bind group at slot {slot}"
                            )));
                        };
                        let group = self.bind_groups.get(group_id).ok_or_else(|| {
                            WebGpuError::Validation("unknown bind group in render pass".into())
                        })?;
                        if group.layout != *expected_layout {
                            return Err(WebGpuError::Validation(format!(
                                "bind group at slot {slot} layout mismatch"
                            )));
                        }
                    }
                    for &(buf_id, offset, size) in draw.vertex_buffers.values() {
                        let buf = self.buffers.get(&buf_id).ok_or_else(|| {
                            WebGpuError::Validation("unknown vertex buffer in render pass".into())
                        })?;
                        if buf.destroyed || buf.map_state != BufferMapState::Unmapped {
                            return Err(WebGpuError::InvalidState(
                                "vertex buffer is destroyed or mapped".into(),
                            ));
                        }
                        if !buf.usage.contains(BufferUsage::VERTEX) {
                            return Err(WebGpuError::Validation(
                                "vertex buffer lacks VERTEX usage".into(),
                            ));
                        }
                        let len = size.unwrap_or_else(|| buf.size.saturating_sub(offset));
                        let end = offset.checked_add(len).ok_or_else(|| {
                            WebGpuError::Validation("vertex buffer range overflow".into())
                        })?;
                        if end > buf.size {
                            return Err(WebGpuError::Validation(
                                "vertex buffer range exceeds buffer size".into(),
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn execute_command(&mut self, cmd: &RecordedCommand) {
        match cmd {
            RecordedCommand::CopyBufferToBuffer {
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
                let bytes = self.buffers[src].shadow[s_start..s_end].to_vec();
                if let Some(dest) = self.buffers.get_mut(dst) {
                    dest.shadow[d_start..d_end].copy_from_slice(&bytes);
                }
            }
            RecordedCommand::ClearBuffer {
                buffer,
                offset,
                size,
            } => {
                let start = *offset as usize;
                let end = (*offset + *size) as usize;
                if let Some(buf) = self.buffers.get_mut(buffer) {
                    buf.shadow[start..end].fill(0);
                }
            }
            RecordedCommand::ComputePass { .. } | RecordedCommand::RenderPass { .. } => {
                self.submitted_passes = self.submitted_passes.saturating_add(1);
            }
        }
    }
}

/// Command submission and buffer upload queue for a [`WebGpuDevice`].
#[derive(Debug)]
pub struct GpuQueue<'a> {
    device: &'a mut WebGpuDevice,
}

impl GpuQueue<'_> {
    /// Upload `data` into `buffer` starting at `offset`.
    ///
    /// Enforces 4-byte alignment on `offset` and `data.len()`, `COPY_DST`
    /// usage, bounds, and unmapped state.
    pub fn write_buffer(
        &mut self,
        buffer: GpuBufferId,
        offset: u64,
        data: &[u8],
    ) -> Result<(), WebGpuError> {
        self.device.check_alive()?;
        let res = (|| {
            if offset % 4 != 0 || data.len() % 4 != 0 {
                return Err(WebGpuError::Validation(
                    "write_buffer offset and data length must be 4-byte aligned".into(),
                ));
            }
            let buf = self
                .device
                .buffers
                .get_mut(&buffer)
                .ok_or_else(|| WebGpuError::Validation("unknown buffer ID".into()))?;
            if buf.destroyed {
                return Err(WebGpuError::InvalidState(
                    "cannot write to a destroyed buffer".into(),
                ));
            }
            if buf.map_state != BufferMapState::Unmapped {
                return Err(WebGpuError::InvalidState(
                    "cannot write to a mapped buffer".into(),
                ));
            }
            if !buf.usage.contains(BufferUsage::COPY_DST) {
                return Err(WebGpuError::Validation(
                    "write_buffer target lacks COPY_DST usage".into(),
                ));
            }
            let len = u64::try_from(data.len())
                .map_err(|_| WebGpuError::Validation("write_buffer length overflow".into()))?;
            let end = offset
                .checked_add(len)
                .ok_or_else(|| WebGpuError::Validation("write_buffer range overflow".into()))?;
            if end > buf.size {
                return Err(WebGpuError::Validation(
                    "write_buffer range exceeds buffer size".into(),
                ));
            }
            let start_idx = offset as usize;
            let end_idx = end as usize;
            buf.shadow[start_idx..end_idx].copy_from_slice(data);
            Ok(())
        })();
        res.map_err(|err| self.device.record_error(err))
    }

    /// Atomically validate and execute all submitted [`GpuCommandBuffer`]s.
    ///
    /// If any command in any buffer fails validation, no buffer state is
    /// mutated.
    pub fn submit(&mut self, command_buffers: &[GpuCommandBuffer]) -> Result<(), WebGpuError> {
        self.device.check_alive()?;
        if command_buffers.len() > self.device.limits.max_command_buffers {
            let err = WebGpuError::LimitExceeded(format!(
                "submit count {} exceeds max_command_buffers {}",
                command_buffers.len(),
                self.device.limits.max_command_buffers
            ));
            return Err(self.device.record_error(err));
        }
        // Phase 1: validate every command before mutating any state.
        for cb in command_buffers {
            for cmd in &cb.commands {
                if let Err(err) = self.device.validate_command(cmd) {
                    return Err(self.device.record_error(err));
                }
            }
        }
        // Phase 2: execute validated commands in order.
        for cb in command_buffers {
            for cmd in &cb.commands {
                self.device.execute_command(cmd);
            }
        }
        Ok(())
    }
}
