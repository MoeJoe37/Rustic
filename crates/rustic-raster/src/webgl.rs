//! Bounded, safe-Rust WebGL 1.0 and WebGL 2.0 state machine, GLSL ES 1.00 /
//! 3.00 validator and WGSL translator, and deterministic software rasterizer.
//!
//! All resource allocations, shader nesting depths, buffer/texture byte totals,
//! and draw vertex counts are strictly bounded by [`WebGlLimits`], preserving
//! existing state atomically on any validation or limit failure.

use std::collections::{HashMap, VecDeque};
use std::fmt;

// ---- Standard WebGL / OpenGL ES Constants ----------------------------------

/// No error has been recorded.
pub const NO_ERROR: u32 = 0;
/// An unacceptable value has been specified for an enumerated argument.
pub const INVALID_ENUM: u32 = 0x0500;
/// A numeric argument is out of range.
pub const INVALID_VALUE: u32 = 0x0501;
/// The specified command is not allowed for the current state.
pub const INVALID_OPERATION: u32 = 0x0502;
/// Not enough memory is left to execute the command.
pub const OUT_OF_MEMORY: u32 = 0x0505;
/// The currently bound framebuffer is not framebuffer complete.
pub const INVALID_FRAMEBUFFER_OPERATION: u32 = 0x0506;
/// The WebGL context has been lost.
pub const CONTEXT_LOST_WEBGL: u32 = 0x9242;

/// Clear bit for the depth buffer.
pub const DEPTH_BUFFER_BIT: u32 = 0x0100;
/// Clear bit for the stencil buffer.
pub const STENCIL_BUFFER_BIT: u32 = 0x0400;
/// Clear bit for the color buffer.
pub const COLOR_BUFFER_BIT: u32 = 0x4000;

/// Draw mode: individual points.
pub const POINTS: u32 = 0x0000;
/// Draw mode: pairs of vertices as line segments.
pub const LINES: u32 = 0x0001;
/// Draw mode: closed loop of line segments.
pub const LINE_LOOP: u32 = 0x0002;
/// Draw mode: connected strip of line segments.
pub const LINE_STRIP: u32 = 0x0003;
/// Draw mode: triples of vertices as triangles.
pub const TRIANGLES: u32 = 0x0004;
/// Draw mode: connected strip of triangles.
pub const TRIANGLE_STRIP: u32 = 0x0005;
/// Draw mode: fan of triangles sharing the first vertex.
pub const TRIANGLE_FAN: u32 = 0x0006;

/// Blend factor: `(0, 0, 0, 0)`.
pub const ZERO: u32 = 0;
/// Blend factor: `(1, 1, 1, 1)`.
pub const ONE: u32 = 1;
/// Blend factor: source color.
pub const SRC_COLOR: u32 = 0x0300;
/// Blend factor: `1 - source color`.
pub const ONE_MINUS_SRC_COLOR: u32 = 0x0301;
/// Blend factor: source alpha.
pub const SRC_ALPHA: u32 = 0x0302;
/// Blend factor: `1 - source alpha`.
pub const ONE_MINUS_SRC_ALPHA: u32 = 0x0303;
/// Blend factor: destination alpha.
pub const DST_ALPHA: u32 = 0x0304;
/// Blend factor: `1 - destination alpha`.
pub const ONE_MINUS_DST_ALPHA: u32 = 0x0305;
/// Blend factor: destination color.
pub const DST_COLOR: u32 = 0x0306;
/// Blend factor: `1 - destination color`.
pub const ONE_MINUS_DST_COLOR: u32 = 0x0307;

/// Depth comparison: never pass.
pub const NEVER: u32 = 0x0200;
/// Depth comparison: pass if incoming < stored.
pub const LESS: u32 = 0x0201;
/// Depth comparison: pass if incoming == stored.
pub const EQUAL: u32 = 0x0202;
/// Depth comparison: pass if incoming <= stored.
pub const LEQUAL: u32 = 0x0203;
/// Depth comparison: pass if incoming > stored.
pub const GREATER: u32 = 0x0204;
/// Depth comparison: pass if incoming != stored.
pub const NOTEQUAL: u32 = 0x0205;
/// Depth comparison: pass if incoming >= stored.
pub const GEQUAL: u32 = 0x0206;
/// Depth comparison: always pass.
pub const ALWAYS: u32 = 0x0207;

/// Face culling: front faces.
pub const FRONT: u32 = 0x0404;
/// Face culling: back faces.
pub const BACK: u32 = 0x0405;
/// Face culling: front and back faces.
pub const FRONT_AND_BACK: u32 = 0x0408;
/// Front-face winding: clockwise.
pub const CW: u32 = 0x0900;
/// Front-face winding: counter-clockwise.
pub const CCW: u32 = 0x0901;

/// Capability: face culling.
pub const CULL_FACE: u32 = 0x0B44;
/// Capability: depth testing.
pub const DEPTH_TEST: u32 = 0x0B71;
/// Capability: alpha blending.
pub const BLEND: u32 = 0x0BE2;
/// Capability: scissor test.
pub const SCISSOR_TEST: u32 = 0x0C11;

/// Buffer binding target: vertex attributes.
pub const ARRAY_BUFFER: u32 = 0x8892;
/// Buffer binding target: element indices.
pub const ELEMENT_ARRAY_BUFFER: u32 = 0x8893;
/// Buffer usage hint: stream draw.
pub const STREAM_DRAW: u32 = 0x88E0;
/// Buffer usage hint: static draw.
pub const STATIC_DRAW: u32 = 0x88E4;
/// Buffer usage hint: dynamic draw.
pub const DYNAMIC_DRAW: u32 = 0x88E8;

/// Data type: signed 8-bit integer.
pub const BYTE: u32 = 0x1400;
/// Data type: unsigned 8-bit integer.
pub const UNSIGNED_BYTE: u32 = 0x1401;
/// Data type: signed 16-bit integer.
pub const SHORT: u32 = 0x1402;
/// Data type: unsigned 16-bit integer.
pub const UNSIGNED_SHORT: u32 = 0x1403;
/// Data type: signed 32-bit integer.
pub const INT: u32 = 0x1404;
/// Data type: unsigned 32-bit integer.
pub const UNSIGNED_INT: u32 = 0x1405;
/// Data type: 32-bit IEEE float.
pub const FLOAT: u32 = 0x1406;

/// Pixel format: alpha only.
pub const ALPHA: u32 = 0x1906;
/// Pixel format: RGB.
pub const RGB: u32 = 0x1907;
/// Pixel format: RGBA.
pub const RGBA: u32 = 0x1908;
/// Pixel format: luminance.
pub const LUMINANCE: u32 = 0x1909;
/// Pixel format: luminance + alpha.
pub const LUMINANCE_ALPHA: u32 = 0x190A;

/// Shader type: fragment shader.
pub const FRAGMENT_SHADER: u32 = 0x8B30;
/// Shader type: vertex shader.
pub const VERTEX_SHADER: u32 = 0x8B31;
/// Shader/program parameter: deletion flag.
pub const DELETE_STATUS: u32 = 0x8B80;
/// Shader parameter: compile status.
pub const COMPILE_STATUS: u32 = 0x8B81;
/// Program parameter: link status.
pub const LINK_STATUS: u32 = 0x8B82;
/// Program parameter: validation status.
pub const VALIDATE_STATUS: u32 = 0x8B83;
/// Program parameter: attached shader count.
pub const ATTACHED_SHADERS: u32 = 0x8B85;
/// Program parameter: active uniform count.
pub const ACTIVE_UNIFORMS: u32 = 0x8B86;
/// Program parameter: active attribute count.
pub const ACTIVE_ATTRIBUTES: u32 = 0x8B89;

/// Texture target: 2D texture.
pub const TEXTURE_2D: u32 = 0x0DE1;
/// Texture unit 0.
pub const TEXTURE0: u32 = 0x84C0;
/// Texture parameter: magnification filter.
pub const TEXTURE_MAG_FILTER: u32 = 0x2800;
/// Texture parameter: minification filter.
pub const TEXTURE_MIN_FILTER: u32 = 0x2801;
/// Texture parameter: S wrap mode.
pub const TEXTURE_WRAP_S: u32 = 0x2802;
/// Texture parameter: T wrap mode.
pub const TEXTURE_WRAP_T: u32 = 0x2803;
/// Filter mode: nearest-neighbor.
pub const NEAREST: u32 = 0x2600;
/// Filter mode: linear interpolation.
pub const LINEAR: u32 = 0x2601;
/// Wrap mode: repeat.
pub const REPEAT: u32 = 0x2901;
/// Wrap mode: clamp to edge.
pub const CLAMP_TO_EDGE: u32 = 0x812F;
/// Wrap mode: mirrored repeat.
pub const MIRRORED_REPEAT: u32 = 0x8370;

/// Framebuffer target.
pub const FRAMEBUFFER: u32 = 0x8D40;
/// Framebuffer attachment: color attachment 0.
pub const COLOR_ATTACHMENT0: u32 = 0x8CE0;
/// Framebuffer attachment: depth attachment.
pub const DEPTH_ATTACHMENT: u32 = 0x8D00;
/// Framebuffer status: complete.
pub const FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
/// Framebuffer status: incomplete attachment.
pub const FRAMEBUFFER_INCOMPLETE_ATTACHMENT: u32 = 0x8CD6;
/// Framebuffer status: missing attachment.
pub const FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT: u32 = 0x8CD7;
/// Framebuffer status: unsupported combination.
pub const FRAMEBUFFER_UNSUPPORTED: u32 = 0x8CDD;

/// Parameter: GL vendor string.
pub const VENDOR: u32 = 0x1F00;
/// Parameter: GL renderer string.
pub const RENDERER: u32 = 0x1F01;
/// Parameter: GL version string.
pub const VERSION: u32 = 0x1F02;
/// Parameter: GLSL shading language version string.
pub const SHADING_LANGUAGE_VERSION: u32 = 0x8B8C;
/// Parameter: maximum texture dimension.
pub const MAX_TEXTURE_SIZE: u32 = 0x0D33;
/// Parameter: maximum vertex attribute count.
pub const MAX_VERTEX_ATTRIBS: u32 = 0x8869;
/// Parameter: maximum viewport dimensions.
pub const MAX_VIEWPORT_DIMS: u32 = 0x0D3A;
/// Parameter: current viewport rectangle.
pub const VIEWPORT: u32 = 0x0BA2;
/// Parameter: current scissor rectangle.
pub const SCISSOR_BOX: u32 = 0x0C10;
/// Parameter: current clear color.
pub const COLOR_CLEAR_VALUE: u32 = 0x0C22;
/// Parameter: current clear depth.
pub const DEPTH_CLEAR_VALUE: u32 = 0x0B73;
/// Parameter: active texture unit.
pub const ACTIVE_TEXTURE: u32 = 0x84E0;
/// Parameter: currently bound program.
pub const CURRENT_PROGRAM: u32 = 0x8B8D;
/// Parameter: currently bound `ARRAY_BUFFER`.
pub const ARRAY_BUFFER_BINDING: u32 = 0x8894;
/// Parameter: currently bound `ELEMENT_ARRAY_BUFFER`.
pub const ELEMENT_ARRAY_BUFFER_BINDING: u32 = 0x8895;
/// Parameter: currently bound framebuffer.
pub const FRAMEBUFFER_BINDING: u32 = 0x8CA6;
/// Parameter: currently bound vertex array object (WebGL 2).
pub const VERTEX_ARRAY_BINDING: u32 = 0x85B5;

// ---- Core Enums, Limits & Errors -------------------------------------------

/// WebGL specification version.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WebGlVersion {
    /// WebGL 1.0 (OpenGL ES 2.0 / GLSL ES 1.00).
    WebGl1,
    /// WebGL 2.0 (OpenGL ES 3.0 / GLSL ES 3.00).
    WebGl2,
}

/// Shader pipeline stage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShaderStage {
    /// Vertex shader stage.
    Vertex,
    /// Fragment shader stage.
    Fragment,
}

/// Strict resource and complexity limits for a [`WebGlContext`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WebGlLimits {
    /// Maximum drawing buffer width in pixels.
    pub max_width: u32,
    /// Maximum drawing buffer height in pixels.
    pub max_height: u32,
    /// Maximum RGBA8 + depth bytes for the drawing buffer.
    pub max_framebuffer_bytes: usize,
    /// Maximum live buffer objects.
    pub max_buffers: usize,
    /// Maximum total allocated buffer bytes across all buffers.
    pub max_buffer_bytes: usize,
    /// Maximum live texture objects.
    pub max_textures: usize,
    /// Maximum texture width or height in texels.
    pub max_texture_dim: u32,
    /// Maximum total allocated texture bytes across all textures.
    pub max_texture_bytes: usize,
    /// Maximum live shader objects.
    pub max_shaders: usize,
    /// Maximum GLSL source size in bytes per shader.
    pub max_shader_source_bytes: usize,
    /// Maximum brace/parenthesis nesting depth in GLSL source.
    pub max_shader_nesting_depth: usize,
    /// Maximum live program objects.
    pub max_programs: usize,
    /// Maximum live vertex array objects (WebGL 2).
    pub max_vertex_arrays: usize,
    /// Maximum live framebuffer objects.
    pub max_framebuffers: usize,
    /// Maximum number of vertex attribute slots.
    pub max_vertex_attribs: u32,
    /// Maximum vertices in a single draw call.
    pub max_draw_vertices: usize,
    /// Maximum queued GL error codes.
    pub max_error_queue: usize,
}

impl Default for WebGlLimits {
    fn default() -> Self {
        Self {
            max_width: 4096,
            max_height: 4096,
            max_framebuffer_bytes: 64 * 1024 * 1024,
            max_buffers: 1024,
            max_buffer_bytes: 64 * 1024 * 1024,
            max_textures: 512,
            max_texture_dim: 4096,
            max_texture_bytes: 64 * 1024 * 1024,
            max_shaders: 256,
            max_shader_source_bytes: 256 * 1024,
            max_shader_nesting_depth: 64,
            max_programs: 128,
            max_vertex_arrays: 256,
            max_framebuffers: 64,
            max_vertex_attribs: 16,
            max_draw_vertices: 1_000_000,
            max_error_queue: 64,
        }
    }
}

/// Errors returned directly by WebGL context construction, shader translation,
/// or security-sensitive pixel reads.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WebGlError {
    /// Requested framebuffer dimensions exceed limits or overflow.
    InvalidDimensions {
        /// Requested width.
        width: u32,
        /// Requested height.
        height: u32,
    },
    /// Operation rejected because the context is origin-tainted.
    SecurityError,
    /// A configured resource or complexity limit was exceeded.
    LimitExceeded(&'static str),
    /// Allocation would overflow or exceed memory budget.
    OutOfMemory,
    /// GLSL shader validation or WGSL translation failed.
    ShaderValidation(String),
}

impl fmt::Display for WebGlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions { width, height } => {
                write!(f, "invalid WebGL framebuffer dimensions {width}x{height}")
            }
            Self::SecurityError => {
                write!(f, "SecurityError: the WebGL canvas has been tainted")
            }
            Self::LimitExceeded(what) => write!(f, "WebGL limit exceeded: {what}"),
            Self::OutOfMemory => write!(f, "WebGL out of memory"),
            Self::ShaderValidation(msg) => write!(f, "GLSL validation error: {msg}"),
        }
    }
}

impl std::error::Error for WebGlError {}

// ---- Resource Identifiers --------------------------------------------------

/// Opaque identifier for a WebGL shader object.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ShaderId(pub u32);

/// Opaque identifier for a WebGL program object.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ProgramId(pub u32);

/// Opaque identifier for a WebGL buffer object.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct BufferId(pub u32);

/// Opaque identifier for a WebGL vertex array object.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct VertexArrayId(pub u32);

/// Opaque identifier for a WebGL texture object.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TextureId(pub u32);

/// Opaque identifier for a WebGL framebuffer object.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct FramebufferId(pub u32);

/// Location of a named uniform within a linked program.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UniformLocation {
    /// Owning program identifier.
    pub program: ProgramId,
    /// Uniform variable name.
    pub name: String,
    /// Deterministic binding index.
    pub index: u32,
}

/// Value returned by `get_parameter`.
#[derive(Clone, Debug, PartialEq)]
pub enum ParameterValue {
    /// String parameter (e.g. `VERSION`, `VENDOR`, `RENDERER`).
    String(String),
    /// Signed integer parameter (e.g. `MAX_TEXTURE_SIZE`, `MAX_VERTEX_ATTRIBS`).
    Int(i32),
    /// Floating-point parameter (e.g. `DEPTH_CLEAR_VALUE`).
    Float(f32),
    /// Two-element integer vector (e.g. `MAX_VIEWPORT_DIMS`).
    Int2([i32; 2]),
    /// Four-element integer vector (e.g. `VIEWPORT`, `SCISSOR_BOX`).
    Int4([i32; 4]),
    /// Four-element float vector (e.g. `COLOR_CLEAR_VALUE`).
    Float4([f32; 4]),
    /// Boolean parameter.
    Bool(bool),
    /// Null / unbound object parameter.
    Null,
}

// ---- GLSL ES 1.00 / 3.00 Validator & WGSL Translator -----------------------

/// A declared shader interface variable (attribute, uniform, varying, or output).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShaderVariable {
    /// Variable identifier.
    pub name: String,
    /// GLSL type name (e.g. `"vec4"`, `"mat4"`, `"sampler2D"`).
    pub glsl_type: String,
    /// Equivalent WGSL type name.
    pub wgsl_type: String,
    /// Assigned location or binding index.
    pub slot: u32,
}

/// Result of validating a GLSL ES 1.00 / 3.00 shader and translating it to WGSL.
#[derive(Clone, Debug, PartialEq)]
pub struct TranslatedShader {
    /// Pipeline stage.
    pub stage: ShaderStage,
    /// Detected GLSL ES version (`100` or `300`).
    pub glsl_version: u32,
    /// Translated WGSL source ready for `wgpu` shader module creation.
    pub wgsl: String,
    /// Declared vertex attributes (`attribute` or vertex `in`).
    pub attributes: Vec<ShaderVariable>,
    /// Declared uniforms (`uniform`).
    pub uniforms: Vec<ShaderVariable>,
    /// Declared varyings (`varying`, vertex `out`, or fragment `in`).
    pub varyings: Vec<ShaderVariable>,
    /// Declared fragment outputs (`out vec4 ...` in GLSL 300 es).
    pub outputs: Vec<ShaderVariable>,
    /// Constant RGBA color literal parsed from the fragment output assignment,
    /// if the fragment shader assigns a literal `vec4(r, g, b, a)`.
    pub constant_frag_color: Option<[f32; 4]>,
    /// Whether the fragment shader references a `vec4` uniform in its output.
    pub uses_uniform_color: bool,
    /// Whether the fragment shader references a varying in its output.
    pub uses_varying_color: bool,
    /// Whether the fragment shader samples a `sampler2D`.
    pub uses_texture_sample: bool,
}

const DISALLOWED_KEYWORDS: &[&str] = &[
    "goto",
    "sizeof",
    "extern",
    "static",
    "inline",
    "typedef",
    "union",
    "enum",
    "double",
    "dvec2",
    "dvec3",
    "dvec4",
    "asm",
    "class",
    "namespace",
    "template",
    "using",
];

fn glsl_type_to_wgsl(ty: &str) -> Option<&'static str> {
    match ty {
        "float" => Some("f32"),
        "int" => Some("i32"),
        "uint" => Some("u32"),
        "bool" => Some("bool"),
        "vec2" => Some("vec2<f32>"),
        "vec3" => Some("vec3<f32>"),
        "vec4" => Some("vec4<f32>"),
        "ivec2" => Some("vec2<i32>"),
        "ivec3" => Some("vec3<i32>"),
        "ivec4" => Some("vec4<i32>"),
        "uvec2" => Some("vec2<u32>"),
        "uvec3" => Some("vec3<u32>"),
        "uvec4" => Some("vec4<u32>"),
        "mat2" => Some("mat2x2<f32>"),
        "mat3" => Some("mat3x3<f32>"),
        "mat4" => Some("mat4x4<f32>"),
        "sampler2D" => Some("texture_2d<f32>"),
        _ => None,
    }
}

fn strip_glsl_comments(src: &str) -> Result<String, WebGlError> {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            let mut closed = false;
            while i + 1 < bytes.len() {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            if !closed {
                return Err(WebGlError::ShaderValidation(
                    "unterminated block comment".to_owned(),
                ));
            }
        } else {
            let ch = src[i..].chars().next().ok_or_else(|| {
                WebGlError::ShaderValidation("invalid UTF-8 in shader source".to_owned())
            })?;
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    Ok(out)
}

fn check_nesting_and_tokens(src: &str, max_depth: usize) -> Result<(), WebGlError> {
    let mut stack: Vec<char> = Vec::new();
    let mut ident = String::new();
    for ch in src.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            ident.push(ch);
        } else {
            if !ident.is_empty() {
                if DISALLOWED_KEYWORDS.contains(&ident.as_str()) {
                    return Err(WebGlError::ShaderValidation(format!(
                        "disallowed keyword `{ident}`"
                    )));
                }
                ident.clear();
            }
            match ch {
                '{' | '(' | '[' => {
                    stack.push(ch);
                    if stack.len() > max_depth {
                        return Err(WebGlError::ShaderValidation(
                            "shader nesting depth exceeds limit".to_owned(),
                        ));
                    }
                }
                '}' | ')' | ']' => {
                    let expected = match ch {
                        '}' => '{',
                        ')' => '(',
                        _ => '[',
                    };
                    if stack.pop() != Some(expected) {
                        return Err(WebGlError::ShaderValidation(format!(
                            "mismatched closing delimiter `{ch}`"
                        )));
                    }
                }
                _ => {}
            }
        }
    }
    if !ident.is_empty() && DISALLOWED_KEYWORDS.contains(&ident.as_str()) {
        return Err(WebGlError::ShaderValidation(format!(
            "disallowed keyword `{ident}`"
        )));
    }
    if !stack.is_empty() {
        return Err(WebGlError::ShaderValidation(
            "unclosed delimiter in shader source".to_owned(),
        ));
    }
    Ok(())
}

fn is_valid_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn parse_layout_location(prefix: &str) -> Result<Option<u32>, WebGlError> {
    let trimmed = prefix.trim();
    if !trimmed.starts_with("layout") {
        return Ok(None);
    }
    let Some(open) = trimmed.find('(') else {
        return Err(WebGlError::ShaderValidation(
            "malformed layout qualifier".to_owned(),
        ));
    };
    let Some(close) = trimmed.find(')') else {
        return Err(WebGlError::ShaderValidation(
            "malformed layout qualifier".to_owned(),
        ));
    };
    let inner = &trimmed[open + 1..close];
    for part in inner.split(',') {
        let kv: Vec<&str> = part.split('=').collect();
        if kv.len() == 2 && kv[0].trim() == "location" {
            let loc = kv[1].trim().parse::<u32>().map_err(|_| {
                WebGlError::ShaderValidation("invalid layout location integer".to_owned())
            })?;
            return Ok(Some(loc));
        }
    }
    Ok(None)
}

fn parse_vec4_literal(expr: &str) -> Option<[f32; 4]> {
    let trimmed = expr.trim();
    let rest = trimmed.strip_prefix("vec4")?;
    let rest = rest.trim();
    let inner = rest.strip_prefix('(')?.strip_suffix(')')?;
    let parts: Vec<&str> = inner.split(',').collect();
    if parts.len() == 4 {
        let r = parts[0].trim().parse::<f32>().ok()?;
        let g = parts[1].trim().parse::<f32>().ok()?;
        let b = parts[2].trim().parse::<f32>().ok()?;
        let a = parts[3].trim().parse::<f32>().ok()?;
        return Some([r, g, b, a]);
    }
    if parts.len() == 1 {
        let v = parts[0].trim().parse::<f32>().ok()?;
        return Some([v, v, v, v]);
    }
    None
}

fn extract_main_body(src: &str) -> Result<&str, WebGlError> {
    let mut search_from = 0;
    while let Some(pos) = src[search_from..].find("main") {
        let abs = search_from + pos;
        let before_ok = abs == 0
            || !src[..abs]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let after = &src[abs + 4..];
        let after_trimmed = after.trim_start();
        if before_ok && after_trimmed.starts_with('(') {
            let before = src[..abs].trim_end();
            if before.ends_with("void") {
                let Some(close_paren) = after_trimmed.find(')') else {
                    return Err(WebGlError::ShaderValidation(
                        "malformed main() signature".to_owned(),
                    ));
                };
                let params = after_trimmed[1..close_paren].trim();
                if !params.is_empty() && params != "void" {
                    return Err(WebGlError::ShaderValidation(
                        "main() must take no parameters".to_owned(),
                    ));
                }
                let after_params = after_trimmed[close_paren + 1..].trim_start();
                if !after_params.starts_with('{') {
                    return Err(WebGlError::ShaderValidation(
                        "missing opening brace for main()".to_owned(),
                    ));
                }
                let mut depth = 0usize;
                for (idx, ch) in after_params.char_indices() {
                    if ch == '{' {
                        depth += 1;
                    } else if ch == '}' {
                        depth -= 1;
                        if depth == 0 {
                            return Ok(&after_params[1..idx]);
                        }
                    }
                }
                return Err(WebGlError::ShaderValidation(
                    "unterminated main() body".to_owned(),
                ));
            }
        }
        search_from = abs + 4;
    }
    Err(WebGlError::ShaderValidation(
        "shader must define `void main()`".to_owned(),
    ))
}

fn replace_ident(input: &str, needle: &str, replacement: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find(needle) {
        let before_ok = pos == 0
            || !rest[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
        let end = pos + needle.len();
        let after_ok = end == rest.len()
            || !rest[end..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        if before_ok && after_ok {
            out.push_str(&rest[..pos]);
            out.push_str(replacement);
            rest = &rest[end..];
        } else {
            out.push_str(&rest[..end]);
            rest = &rest[end..];
        }
    }
    out.push_str(rest);
    out
}

fn translate_expr_to_wgsl(
    expr: &str,
    stage: ShaderStage,
    attributes: &[ShaderVariable],
    varyings: &[ShaderVariable],
    uniforms: &[ShaderVariable],
) -> String {
    let mut s = expr.to_owned();
    s = replace_ident(&s, "vec2", "vec2<f32>");
    s = replace_ident(&s, "vec3", "vec3<f32>");
    s = replace_ident(&s, "vec4", "vec4<f32>");
    s = replace_ident(&s, "mat2", "mat2x2<f32>");
    s = replace_ident(&s, "mat3", "mat3x3<f32>");
    s = replace_ident(&s, "mat4", "mat4x4<f32>");

    match stage {
        ShaderStage::Vertex => {
            for attr in attributes {
                s = replace_ident(&s, &attr.name, &format!("in.{}", attr.name));
            }
            for var in varyings {
                s = replace_ident(&s, &var.name, &format!("out.{}", var.name));
            }
        }
        ShaderStage::Fragment => {
            for var in varyings {
                s = replace_ident(&s, &var.name, &format!("in.{}", var.name));
            }
            for uni in uniforms {
                if uni.glsl_type == "sampler2D" {
                    let old_call_1 = format!("texture2D({},", uni.name);
                    let old_call_2 = format!("texture({},", uni.name);
                    let new_call = format!("textureSample({}_tex, {}_samp,", uni.name, uni.name);
                    s = s.replace(&old_call_1, &new_call);
                    s = s.replace(&old_call_2, &new_call);
                }
            }
        }
    }
    s
}

/// Validates a GLSL ES 1.00 or 3.00 shader source against WebGL rules and
/// translates it into an equivalent WGSL shader module.
pub fn validate_and_translate_glsl(
    source: &str,
    stage: ShaderStage,
    version: WebGlVersion,
    limits: &WebGlLimits,
) -> Result<TranslatedShader, WebGlError> {
    if source.is_empty() {
        return Err(WebGlError::ShaderValidation(
            "shader source is empty".to_owned(),
        ));
    }
    if source.len() > limits.max_shader_source_bytes {
        return Err(WebGlError::LimitExceeded("shader source size"));
    }

    let cleaned = strip_glsl_comments(source)?;
    check_nesting_and_tokens(&cleaned, limits.max_shader_nesting_depth)?;

    // Parse optional #version directive (must appear on first non-empty line).
    let mut glsl_version = 100u32;
    let mut seen_code = false;
    let mut body_without_directives = String::with_capacity(cleaned.len());

    for line in cleaned.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            body_without_directives.push('\n');
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("#version") {
            if seen_code {
                return Err(WebGlError::ShaderValidation(
                    "#version must appear on the first non-empty line".to_owned(),
                ));
            }
            let spec = rest.trim();
            match spec {
                "100" => {
                    glsl_version = 100;
                }
                "300 es" => {
                    if version == WebGlVersion::WebGl1 {
                        return Err(WebGlError::ShaderValidation(
                            "#version 300 es is not supported in WebGL 1".to_owned(),
                        ));
                    }
                    glsl_version = 300;
                }
                _ => {
                    return Err(WebGlError::ShaderValidation(format!(
                        "unsupported GLSL version `{spec}`"
                    )));
                }
            }
            seen_code = true;
            continue;
        }
        if trimmed.starts_with('#') {
            // Allow #define / #ifdef / #endif / #extension / #pragma directives.
            seen_code = true;
            continue;
        }
        seen_code = true;
        body_without_directives.push_str(line);
        body_without_directives.push('\n');
    }

    let main_body = extract_main_body(&body_without_directives)?;

    // Extract global declarations outside of `{ ... }` blocks.
    let mut global_text = String::new();
    let mut depth = 0usize;
    for ch in body_without_directives.chars() {
        if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth = depth.saturating_sub(1);
        } else if depth == 0 {
            global_text.push(ch);
        }
    }

    let mut attributes: Vec<ShaderVariable> = Vec::new();
    let mut uniforms: Vec<ShaderVariable> = Vec::new();
    let mut varyings: Vec<ShaderVariable> = Vec::new();
    let mut outputs: Vec<ShaderVariable> = Vec::new();

    for raw_stmt in global_text.split(';') {
        let stmt = raw_stmt.trim();
        if stmt.is_empty() || stmt.contains("main") {
            continue;
        }

        // Handle precision statements: `precision mediump float;`
        if let Some(rest) = stmt.strip_prefix("precision ") {
            let tokens: Vec<&str> = rest.split_whitespace().collect();
            if tokens.len() != 2 {
                return Err(WebGlError::ShaderValidation(format!(
                    "invalid precision statement `{stmt}`"
                )));
            }
            if !matches!(tokens[0], "lowp" | "mediump" | "highp") {
                return Err(WebGlError::ShaderValidation(format!(
                    "invalid precision qualifier `{}`",
                    tokens[0]
                )));
            }
            if !matches!(tokens[1], "float" | "int" | "sampler2D") {
                return Err(WebGlError::ShaderValidation(format!(
                    "invalid precision target type `{}`",
                    tokens[1]
                )));
            }
            continue;
        }

        let explicit_loc = if stmt.starts_with("layout") {
            if glsl_version < 300 {
                return Err(WebGlError::ShaderValidation(
                    "layout qualifiers require `#version 300 es`".to_owned(),
                ));
            }
            parse_layout_location(stmt)?
        } else {
            None
        };

        let after_layout = if stmt.starts_with("layout") {
            let close = stmt.find(')').ok_or_else(|| {
                WebGlError::ShaderValidation("malformed layout qualifier".to_owned())
            })?;
            stmt[close + 1..].trim()
        } else {
            stmt
        };

        let tokens: Vec<&str> = after_layout.split_whitespace().collect();
        if tokens.len() < 3 {
            continue;
        }

        let qualifier = tokens[0];
        let mut idx = 1;
        if idx < tokens.len() && matches!(tokens[idx], "lowp" | "mediump" | "highp") {
            idx += 1;
        }
        if idx + 1 >= tokens.len() {
            continue;
        }
        let glsl_ty = tokens[idx];
        let raw_name = tokens[idx + 1];
        let name = raw_name.split('[').next().unwrap_or(raw_name).trim();
        if !is_valid_ident(name) {
            return Err(WebGlError::ShaderValidation(format!(
                "invalid identifier `{name}`"
            )));
        }

        let Some(wgsl_ty) = glsl_type_to_wgsl(glsl_ty) else {
            if matches!(
                qualifier,
                "attribute" | "varying" | "uniform" | "in" | "out"
            ) {
                return Err(WebGlError::ShaderValidation(format!(
                    "unsupported GLSL type `{glsl_ty}`"
                )));
            }
            continue;
        };

        match qualifier {
            "attribute" => {
                if glsl_version >= 300 {
                    return Err(WebGlError::ShaderValidation(
                        "`attribute` is disallowed in GLSL 300 es; use `in`".to_owned(),
                    ));
                }
                if stage != ShaderStage::Vertex {
                    return Err(WebGlError::ShaderValidation(
                        "`attribute` is only valid in vertex shaders".to_owned(),
                    ));
                }
                let slot = u32::try_from(attributes.len()).unwrap_or(u32::MAX);
                attributes.push(ShaderVariable {
                    name: name.to_owned(),
                    glsl_type: glsl_ty.to_owned(),
                    wgsl_type: wgsl_ty.to_owned(),
                    slot,
                });
            }
            "varying" => {
                if glsl_version >= 300 {
                    return Err(WebGlError::ShaderValidation(
                        "`varying` is disallowed in GLSL 300 es; use `in`/`out`".to_owned(),
                    ));
                }
                let slot = u32::try_from(varyings.len()).unwrap_or(u32::MAX);
                varyings.push(ShaderVariable {
                    name: name.to_owned(),
                    glsl_type: glsl_ty.to_owned(),
                    wgsl_type: wgsl_ty.to_owned(),
                    slot,
                });
            }
            "in" => {
                if glsl_version < 300 {
                    return Err(WebGlError::ShaderValidation(
                        "global `in` requires `#version 300 es`".to_owned(),
                    ));
                }
                match stage {
                    ShaderStage::Vertex => {
                        let slot = explicit_loc
                            .unwrap_or_else(|| u32::try_from(attributes.len()).unwrap_or(u32::MAX));
                        attributes.push(ShaderVariable {
                            name: name.to_owned(),
                            glsl_type: glsl_ty.to_owned(),
                            wgsl_type: wgsl_ty.to_owned(),
                            slot,
                        });
                    }
                    ShaderStage::Fragment => {
                        let slot = explicit_loc
                            .unwrap_or_else(|| u32::try_from(varyings.len()).unwrap_or(u32::MAX));
                        varyings.push(ShaderVariable {
                            name: name.to_owned(),
                            glsl_type: glsl_ty.to_owned(),
                            wgsl_type: wgsl_ty.to_owned(),
                            slot,
                        });
                    }
                }
            }
            "out" => {
                if glsl_version < 300 {
                    return Err(WebGlError::ShaderValidation(
                        "global `out` requires `#version 300 es`".to_owned(),
                    ));
                }
                match stage {
                    ShaderStage::Vertex => {
                        let slot = explicit_loc
                            .unwrap_or_else(|| u32::try_from(varyings.len()).unwrap_or(u32::MAX));
                        varyings.push(ShaderVariable {
                            name: name.to_owned(),
                            glsl_type: glsl_ty.to_owned(),
                            wgsl_type: wgsl_ty.to_owned(),
                            slot,
                        });
                    }
                    ShaderStage::Fragment => {
                        let slot = explicit_loc
                            .unwrap_or_else(|| u32::try_from(outputs.len()).unwrap_or(u32::MAX));
                        outputs.push(ShaderVariable {
                            name: name.to_owned(),
                            glsl_type: glsl_ty.to_owned(),
                            wgsl_type: wgsl_ty.to_owned(),
                            slot,
                        });
                    }
                }
            }
            "uniform" => {
                let slot = u32::try_from(uniforms.len()).unwrap_or(u32::MAX);
                uniforms.push(ShaderVariable {
                    name: name.to_owned(),
                    glsl_type: glsl_ty.to_owned(),
                    wgsl_type: wgsl_ty.to_owned(),
                    slot,
                });
            }
            _ => {}
        }
    }

    // Stage-specific output validation.
    let mut constant_frag_color = None;
    let mut uses_uniform_color = false;
    let mut uses_varying_color = false;
    let mut uses_texture_sample = false;

    match stage {
        ShaderStage::Vertex => {
            if !main_body.contains("gl_Position") {
                return Err(WebGlError::ShaderValidation(
                    "vertex shader must assign to `gl_Position`".to_owned(),
                ));
            }
        }
        ShaderStage::Fragment => {
            if glsl_version < 300 {
                if !main_body.contains("gl_FragColor") && !main_body.contains("gl_FragData") {
                    return Err(WebGlError::ShaderValidation(
                        "fragment shader must assign to `gl_FragColor`".to_owned(),
                    ));
                }
            } else {
                if main_body.contains("gl_FragColor") {
                    return Err(WebGlError::ShaderValidation(
                        "`gl_FragColor` is disallowed in GLSL 300 es; declare `out vec4`"
                            .to_owned(),
                    ));
                }
                let Some(out_var) = outputs.first() else {
                    return Err(WebGlError::ShaderValidation(
                        "GLSL 300 es fragment shader must declare an `out vec4` variable"
                            .to_owned(),
                    ));
                };
                if !main_body.contains(&out_var.name) {
                    return Err(WebGlError::ShaderValidation(format!(
                        "fragment shader must assign to output `{}`",
                        out_var.name
                    )));
                }
            }

            // Inspect fragment output assignment for software rasterizer hints.
            let target_name = if glsl_version < 300 {
                "gl_FragColor"
            } else {
                outputs.first().map_or("gl_FragColor", |o| o.name.as_str())
            };
            for stmt in main_body.split(';') {
                if let Some((lhs, rhs)) = stmt.split_once('=') {
                    if lhs.trim() == target_name {
                        let rhs_t = rhs.trim();
                        if let Some(lit) = parse_vec4_literal(rhs_t) {
                            constant_frag_color = Some(lit);
                        }
                        for u in &uniforms {
                            if rhs_t.contains(&u.name) {
                                if u.glsl_type == "sampler2D" {
                                    uses_texture_sample = true;
                                } else {
                                    uses_uniform_color = true;
                                }
                            }
                        }
                        for v in &varyings {
                            if rhs_t.contains(&v.name) {
                                uses_varying_color = true;
                            }
                        }
                    }
                }
            }
            if main_body.contains("texture2D(") || main_body.contains("texture(") {
                uses_texture_sample = true;
            }
        }
    }

    // Generate deterministic WGSL output.
    let mut wgsl = String::new();
    let mut binding_idx = 0u32;
    for uni in &uniforms {
        if uni.glsl_type == "sampler2D" {
            wgsl.push_str(&format!(
                "@group(0) @binding({binding_idx}) var {}_tex: texture_2d<f32>;\n",
                uni.name
            ));
            binding_idx += 1;
            wgsl.push_str(&format!(
                "@group(0) @binding({binding_idx}) var {}_samp: sampler;\n",
                uni.name
            ));
            binding_idx += 1;
        } else {
            wgsl.push_str(&format!(
                "@group(0) @binding({binding_idx}) var<uniform> {}: {};\n",
                uni.name, uni.wgsl_type
            ));
            binding_idx += 1;
        }
    }

    match stage {
        ShaderStage::Vertex => {
            if !attributes.is_empty() {
                wgsl.push_str("struct VertexInput {\n");
                for attr in &attributes {
                    wgsl.push_str(&format!(
                        "    @location({}) {}: {},\n",
                        attr.slot, attr.name, attr.wgsl_type
                    ));
                }
                wgsl.push_str("};\n");
            }
            wgsl.push_str("struct VertexOutput {\n");
            wgsl.push_str("    @builtin(position) position: vec4<f32>,\n");
            for var in &varyings {
                wgsl.push_str(&format!(
                    "    @location({}) {}: {},\n",
                    var.slot, var.name, var.wgsl_type
                ));
            }
            wgsl.push_str("};\n");
            if attributes.is_empty() {
                wgsl.push_str("@vertex fn main() -> VertexOutput {\n");
            } else {
                wgsl.push_str("@vertex fn main(in: VertexInput) -> VertexOutput {\n");
            }
            wgsl.push_str("    var out: VertexOutput;\n");
            for raw_stmt in main_body.split(';') {
                let stmt = raw_stmt.trim();
                if stmt.is_empty() {
                    continue;
                }
                let translated = if let Some((lhs, rhs)) = stmt.split_once('=') {
                    let lhs_t = lhs.trim();
                    let rhs_w = translate_expr_to_wgsl(
                        rhs.trim(),
                        stage,
                        &attributes,
                        &varyings,
                        &uniforms,
                    );
                    if lhs_t == "gl_Position" {
                        format!("out.position = {rhs_w};")
                    } else if varyings.iter().any(|v| v.name == lhs_t) {
                        format!("out.{lhs_t} = {rhs_w};")
                    } else {
                        let lhs_w =
                            translate_expr_to_wgsl(lhs_t, stage, &attributes, &varyings, &uniforms);
                        format!("{lhs_w} = {rhs_w};")
                    }
                } else {
                    format!(
                        "{};",
                        translate_expr_to_wgsl(stmt, stage, &attributes, &varyings, &uniforms)
                    )
                };
                wgsl.push_str("    ");
                wgsl.push_str(&translated);
                wgsl.push('\n');
            }
            wgsl.push_str("    return out;\n}\n");
        }
        ShaderStage::Fragment => {
            if !varyings.is_empty() {
                wgsl.push_str("struct FragmentInput {\n");
                for var in &varyings {
                    wgsl.push_str(&format!(
                        "    @location({}) {}: {},\n",
                        var.slot, var.name, var.wgsl_type
                    ));
                }
                wgsl.push_str("};\n");
            }
            let out_loc = outputs.first().map_or(0, |o| o.slot);
            if varyings.is_empty() {
                wgsl.push_str(&format!(
                    "@fragment fn main() -> @location({out_loc}) vec4<f32> {{\n"
                ));
            } else {
                wgsl.push_str(&format!(
                    "@fragment fn main(in: FragmentInput) -> @location({out_loc}) vec4<f32> {{\n"
                ));
            }
            wgsl.push_str("    var frag_color: vec4<f32> = vec4<f32>(0.0, 0.0, 0.0, 1.0);\n");
            let out_name = if glsl_version < 300 {
                "gl_FragColor"
            } else {
                outputs.first().map_or("gl_FragColor", |o| o.name.as_str())
            };
            for raw_stmt in main_body.split(';') {
                let stmt = raw_stmt.trim();
                if stmt.is_empty() {
                    continue;
                }
                let translated = if let Some((lhs, rhs)) = stmt.split_once('=') {
                    let lhs_t = lhs.trim();
                    let rhs_w = translate_expr_to_wgsl(
                        rhs.trim(),
                        stage,
                        &attributes,
                        &varyings,
                        &uniforms,
                    );
                    if lhs_t == out_name {
                        format!("frag_color = {rhs_w};")
                    } else {
                        let lhs_w =
                            translate_expr_to_wgsl(lhs_t, stage, &attributes, &varyings, &uniforms);
                        format!("{lhs_w} = {rhs_w};")
                    }
                } else {
                    format!(
                        "{};",
                        translate_expr_to_wgsl(stmt, stage, &attributes, &varyings, &uniforms)
                    )
                };
                wgsl.push_str("    ");
                wgsl.push_str(&translated);
                wgsl.push('\n');
            }
            wgsl.push_str("    return frag_color;\n}\n");
        }
    }

    Ok(TranslatedShader {
        stage,
        glsl_version,
        wgsl,
        attributes,
        uniforms,
        varyings,
        outputs,
        constant_frag_color,
        uses_uniform_color,
        uses_varying_color,
        uses_texture_sample,
    })
}

// ---- Internal Resource State -----------------------------------------------

#[derive(Clone, Debug)]
struct ShaderObject {
    stage: ShaderStage,
    source: String,
    compiled: bool,
    info_log: String,
    translated: Option<TranslatedShader>,
}

/// Stored uniform value on a linked program.
#[derive(Clone, Copy, Debug, PartialEq)]
enum UniformValue {
    Float1(f32),
    Float2([f32; 2]),
    Float3([f32; 3]),
    Float4([f32; 4]),
    Int1(i32),
    Mat4([f32; 16]),
}

#[derive(Clone, Debug)]
struct ProgramObject {
    vertex_shader: Option<ShaderId>,
    fragment_shader: Option<ShaderId>,
    linked: bool,
    info_log: String,
    attributes: HashMap<String, u32>,
    uniform_slots: HashMap<String, u32>,
    uniform_values: HashMap<String, UniformValue>,
    vertex_translated: Option<TranslatedShader>,
    fragment_translated: Option<TranslatedShader>,
}

#[derive(Clone, Debug)]
struct BufferObject {
    data: Vec<u8>,
    usage: u32,
}

#[derive(Clone, Copy, Debug)]
struct VertexAttribState {
    enabled: bool,
    buffer: Option<BufferId>,
    size: u32,
    data_type: u32,
    normalized: bool,
    stride: usize,
    offset: usize,
}

impl Default for VertexAttribState {
    fn default() -> Self {
        Self {
            enabled: false,
            buffer: None,
            size: 4,
            data_type: FLOAT,
            normalized: false,
            stride: 0,
            offset: 0,
        }
    }
}

#[derive(Clone, Debug)]
struct VertexArrayObject {
    element_array_buffer: Option<BufferId>,
    attribs: Vec<VertexAttribState>,
}

impl VertexArrayObject {
    fn new(max_attribs: u32) -> Self {
        Self {
            element_array_buffer: None,
            attribs: vec![VertexAttribState::default(); max_attribs as usize],
        }
    }
}

#[derive(Clone, Debug)]
struct TextureObject {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    min_filter: u32,
    mag_filter: u32,
    wrap_s: u32,
    wrap_t: u32,
}

impl TextureObject {
    fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            pixels: Vec::new(),
            min_filter: NEAREST,
            mag_filter: LINEAR,
            wrap_s: REPEAT,
            wrap_t: REPEAT,
        }
    }
}

#[derive(Clone, Debug)]
struct FramebufferObject {
    color_attachment: Option<TextureId>,
    depth_buffer: Vec<f32>,
    depth_width: u32,
    depth_height: u32,
}

// ---- WebGlContext ----------------------------------------------------------

/// Safe, bounded WebGL 1.0 and WebGL 2.0 state machine and deterministic
/// software rasterizer.
#[derive(Debug)]
pub struct WebGlContext {
    version: WebGlVersion,
    limits: WebGlLimits,
    width: u32,
    height: u32,
    color_buffer: Vec<u8>,
    depth_buffer: Vec<f32>,
    origin_clean: bool,
    context_lost: bool,
    errors: VecDeque<u32>,

    // Pipeline state
    viewport: [i32; 4],
    scissor: [i32; 4],
    clear_color: [f32; 4],
    clear_depth: f32,
    depth_test: bool,
    depth_func: u32,
    blend: bool,
    blend_src: u32,
    blend_dst: u32,
    scissor_test: bool,
    cull_face: bool,
    cull_face_mode: u32,
    front_face: u32,

    // Resource tables & budgets
    next_id: u32,
    shaders: HashMap<ShaderId, ShaderObject>,
    programs: HashMap<ProgramId, ProgramObject>,
    buffers: HashMap<BufferId, BufferObject>,
    total_buffer_bytes: usize,
    vaos: HashMap<VertexArrayId, VertexArrayObject>,
    default_vao: VertexArrayObject,
    textures: HashMap<TextureId, TextureObject>,
    total_texture_bytes: usize,
    framebuffers: HashMap<FramebufferId, FramebufferObject>,

    // Current bindings
    current_program: Option<ProgramId>,
    bound_array_buffer: Option<BufferId>,
    bound_vao: Option<VertexArrayId>,
    active_texture_unit: u32,
    bound_textures_2d: [Option<TextureId>; 16],
    bound_framebuffer: Option<FramebufferId>,
}

impl WebGlContext {
    /// Creates a new WebGL 1.0 or 2.0 context with the given drawing buffer
    /// dimensions and resource limits.
    pub fn new(
        version: WebGlVersion,
        width: u32,
        height: u32,
        limits: WebGlLimits,
    ) -> Result<Self, WebGlError> {
        let (color_bytes, pixel_count) = checked_fb_sizes(width, height, &limits)?;
        let default_vao = VertexArrayObject::new(limits.max_vertex_attribs);
        Ok(Self {
            version,
            limits,
            width,
            height,
            color_buffer: vec![0u8; color_bytes],
            depth_buffer: vec![1.0f32; pixel_count],
            origin_clean: true,
            context_lost: false,
            errors: VecDeque::new(),
            viewport: [0, 0, width as i32, height as i32],
            scissor: [0, 0, width as i32, height as i32],
            clear_color: [0.0, 0.0, 0.0, 0.0],
            clear_depth: 1.0,
            depth_test: false,
            depth_func: LESS,
            blend: false,
            blend_src: ONE,
            blend_dst: ZERO,
            scissor_test: false,
            cull_face: false,
            cull_face_mode: BACK,
            front_face: CCW,
            next_id: 1,
            shaders: HashMap::new(),
            programs: HashMap::new(),
            buffers: HashMap::new(),
            total_buffer_bytes: 0,
            vaos: HashMap::new(),
            default_vao,
            textures: HashMap::new(),
            total_texture_bytes: 0,
            framebuffers: HashMap::new(),
            current_program: None,
            bound_array_buffer: None,
            bound_vao: None,
            active_texture_unit: 0,
            bound_textures_2d: [None; 16],
            bound_framebuffer: None,
        })
    }

    /// Returns the WebGL specification version (`WebGl1` or `WebGl2`).
    pub fn version(&self) -> WebGlVersion {
        self.version
    }

    /// Returns the active resource limits.
    pub fn limits(&self) -> WebGlLimits {
        self.limits
    }

    /// Returns the drawing buffer width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Returns the drawing buffer height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Resizes the default drawing buffer, clearing it to transparent black.
    /// Preserves the existing buffer atomically on limit failure.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), WebGlError> {
        let (color_bytes, pixel_count) = checked_fb_sizes(width, height, &self.limits)?;
        self.width = width;
        self.height = height;
        self.color_buffer = vec![0u8; color_bytes];
        self.depth_buffer = vec![1.0f32; pixel_count];
        self.viewport = [0, 0, width as i32, height as i32];
        self.scissor = [0, 0, width as i32, height as i32];
        Ok(())
    }

    /// Returns the RGBA8 bytes of the default drawing buffer (bottom-to-top).
    pub fn color_buffer(&self) -> &[u8] {
        &self.color_buffer
    }

    // ---- Error queue, context loss, tainting -------------------------------

    fn push_error(&mut self, code: u32) {
        if self.errors.len() < self.limits.max_error_queue {
            self.errors.push_back(code);
        }
    }

    /// Pops and returns the oldest recorded GL error, or [`NO_ERROR`].
    pub fn get_error(&mut self) -> u32 {
        self.errors.pop_front().unwrap_or(NO_ERROR)
    }

    /// Marks the context as lost and queues [`CONTEXT_LOST_WEBGL`].
    pub fn lose_context(&mut self) {
        if !self.context_lost {
            self.context_lost = true;
            self.push_error(CONTEXT_LOST_WEBGL);
        }
    }

    /// Restores a previously lost context, resetting transient resources.
    pub fn restore_context(&mut self) {
        if self.context_lost {
            self.context_lost = false;
            self.errors.clear();
            self.shaders.clear();
            self.programs.clear();
            self.buffers.clear();
            self.total_buffer_bytes = 0;
            self.vaos.clear();
            self.default_vao = VertexArrayObject::new(self.limits.max_vertex_attribs);
            self.textures.clear();
            self.total_texture_bytes = 0;
            self.framebuffers.clear();
            self.current_program = None;
            self.bound_array_buffer = None;
            self.bound_vao = None;
            self.bound_textures_2d = [None; 16];
            self.bound_framebuffer = None;
            self.color_buffer.fill(0);
            self.depth_buffer.fill(1.0);
        }
    }

    /// Returns `true` if the WebGL context is currently lost.
    pub fn is_context_lost(&self) -> bool {
        self.context_lost
    }

    /// Marks the context as origin-tainted so [`Self::read_pixels`] fails with
    /// [`WebGlError::SecurityError`].
    pub fn mark_tainted(&mut self) {
        self.origin_clean = false;
    }

    /// Returns `true` if the context is origin-clean.
    pub fn is_origin_clean(&self) -> bool {
        self.origin_clean
    }

    fn alloc_id(&mut self) -> Option<u32> {
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1)?;
        Some(id)
    }

    // ---- Queries -----------------------------------------------------------

    /// Queries a WebGL state parameter (`gl.getParameter`).
    pub fn get_parameter(&mut self, pname: u32) -> ParameterValue {
        if self.context_lost {
            return ParameterValue::Null;
        }
        match pname {
            VENDOR => ParameterValue::String("Rustic".to_owned()),
            RENDERER => ParameterValue::String("Rustic WebGL Reference Rasterizer".to_owned()),
            VERSION => ParameterValue::String(match self.version {
                WebGlVersion::WebGl1 => "WebGL 1.0 (Rustic)".to_owned(),
                WebGlVersion::WebGl2 => "WebGL 2.0 (Rustic)".to_owned(),
            }),
            SHADING_LANGUAGE_VERSION => ParameterValue::String(match self.version {
                WebGlVersion::WebGl1 => "WebGL GLSL ES 1.00 (Rustic)".to_owned(),
                WebGlVersion::WebGl2 => "WebGL GLSL ES 3.00 (Rustic)".to_owned(),
            }),
            MAX_TEXTURE_SIZE => ParameterValue::Int(self.limits.max_texture_dim as i32),
            MAX_VERTEX_ATTRIBS => ParameterValue::Int(self.limits.max_vertex_attribs as i32),
            MAX_VIEWPORT_DIMS => {
                ParameterValue::Int2([self.limits.max_width as i32, self.limits.max_height as i32])
            }
            VIEWPORT => ParameterValue::Int4(self.viewport),
            SCISSOR_BOX => ParameterValue::Int4(self.scissor),
            COLOR_CLEAR_VALUE => ParameterValue::Float4(self.clear_color),
            DEPTH_CLEAR_VALUE => ParameterValue::Float(self.clear_depth),
            ACTIVE_TEXTURE => ParameterValue::Int((TEXTURE0 + self.active_texture_unit) as i32),
            DEPTH_TEST => ParameterValue::Bool(self.depth_test),
            BLEND => ParameterValue::Bool(self.blend),
            SCISSOR_TEST => ParameterValue::Bool(self.scissor_test),
            CULL_FACE => ParameterValue::Bool(self.cull_face),
            _ => {
                self.push_error(INVALID_ENUM);
                ParameterValue::Null
            }
        }
    }

    // ---- Pipeline State ----------------------------------------------------

    /// Sets the viewport rectangle.
    pub fn viewport(&mut self, x: i32, y: i32, width: i32, height: i32) {
        if self.context_lost {
            return;
        }
        if width < 0 || height < 0 {
            self.push_error(INVALID_VALUE);
            return;
        }
        self.viewport = [x, y, width, height];
    }

    /// Sets the scissor box rectangle.
    pub fn scissor(&mut self, x: i32, y: i32, width: i32, height: i32) {
        if self.context_lost {
            return;
        }
        if width < 0 || height < 0 {
            self.push_error(INVALID_VALUE);
            return;
        }
        self.scissor = [x, y, width, height];
    }

    /// Sets the clear color used by [`Self::clear`].
    pub fn clear_color(&mut self, r: f32, g: f32, b: f32, a: f32) {
        if self.context_lost {
            return;
        }
        self.clear_color = [
            r.clamp(0.0, 1.0),
            g.clamp(0.0, 1.0),
            b.clamp(0.0, 1.0),
            a.clamp(0.0, 1.0),
        ];
    }

    /// Sets the clear depth used by [`Self::clear`].
    pub fn clear_depth(&mut self, depth: f32) {
        if self.context_lost {
            return;
        }
        self.clear_depth = depth.clamp(0.0, 1.0);
    }

    /// Enables a WebGL capability (`DEPTH_TEST`, `BLEND`, `SCISSOR_TEST`, `CULL_FACE`).
    pub fn enable(&mut self, cap: u32) {
        if self.context_lost {
            return;
        }
        match cap {
            DEPTH_TEST => self.depth_test = true,
            BLEND => self.blend = true,
            SCISSOR_TEST => self.scissor_test = true,
            CULL_FACE => self.cull_face = true,
            _ => self.push_error(INVALID_ENUM),
        }
    }

    /// Disables a WebGL capability.
    pub fn disable(&mut self, cap: u32) {
        if self.context_lost {
            return;
        }
        match cap {
            DEPTH_TEST => self.depth_test = false,
            BLEND => self.blend = false,
            SCISSOR_TEST => self.scissor_test = false,
            CULL_FACE => self.cull_face = false,
            _ => self.push_error(INVALID_ENUM),
        }
    }

    /// Sets the source and destination blending factors.
    pub fn blend_func(&mut self, sfactor: u32, dfactor: u32) {
        if self.context_lost {
            return;
        }
        if !is_valid_blend_factor(sfactor) || !is_valid_blend_factor(dfactor) {
            self.push_error(INVALID_ENUM);
            return;
        }
        self.blend_src = sfactor;
        self.blend_dst = dfactor;
    }

    /// Sets the depth comparison function.
    pub fn depth_func(&mut self, func: u32) {
        if self.context_lost {
            return;
        }
        if !matches!(
            func,
            NEVER | LESS | EQUAL | LEQUAL | GREATER | NOTEQUAL | GEQUAL | ALWAYS
        ) {
            self.push_error(INVALID_ENUM);
            return;
        }
        self.depth_func = func;
    }

    /// Sets which faces are culled when `CULL_FACE` is enabled.
    pub fn cull_face(&mut self, mode: u32) {
        if self.context_lost {
            return;
        }
        if !matches!(mode, FRONT | BACK | FRONT_AND_BACK) {
            self.push_error(INVALID_ENUM);
            return;
        }
        self.cull_face_mode = mode;
    }

    /// Sets the front-face winding order (`CW` or `CCW`).
    pub fn front_face(&mut self, mode: u32) {
        if self.context_lost {
            return;
        }
        if !matches!(mode, CW | CCW) {
            self.push_error(INVALID_ENUM);
            return;
        }
        self.front_face = mode;
    }

    // ---- Shaders -----------------------------------------------------------

    /// Creates a new vertex or fragment shader object.
    pub fn create_shader(&mut self, shader_type: u32) -> Option<ShaderId> {
        if self.context_lost {
            return None;
        }
        let stage = match shader_type {
            VERTEX_SHADER => ShaderStage::Vertex,
            FRAGMENT_SHADER => ShaderStage::Fragment,
            _ => {
                self.push_error(INVALID_ENUM);
                return None;
            }
        };
        if self.shaders.len() >= self.limits.max_shaders {
            self.push_error(OUT_OF_MEMORY);
            return None;
        }
        let Some(raw) = self.alloc_id() else {
            self.push_error(OUT_OF_MEMORY);
            return None;
        };
        let id = ShaderId(raw);
        self.shaders.insert(
            id,
            ShaderObject {
                stage,
                source: String::new(),
                compiled: false,
                info_log: String::new(),
                translated: None,
            },
        );
        Some(id)
    }

    /// Replaces the GLSL source string of a shader object.
    pub fn shader_source(&mut self, id: ShaderId, source: &str) {
        if self.context_lost {
            return;
        }
        if source.len() > self.limits.max_shader_source_bytes {
            self.push_error(OUT_OF_MEMORY);
            return;
        }
        let Some(shader) = self.shaders.get_mut(&id) else {
            self.push_error(INVALID_VALUE);
            return;
        };
        shader.source = source.to_owned();
    }

    /// Compiles a shader object, validating GLSL ES and translating to WGSL.
    pub fn compile_shader(&mut self, id: ShaderId) {
        if self.context_lost {
            return;
        }
        let version = self.version;
        let limits = self.limits;
        let Some(shader) = self.shaders.get_mut(&id) else {
            self.push_error(INVALID_VALUE);
            return;
        };
        match validate_and_translate_glsl(&shader.source, shader.stage, version, &limits) {
            Ok(translated) => {
                shader.compiled = true;
                shader.info_log.clear();
                shader.translated = Some(translated);
            }
            Err(err) => {
                shader.compiled = false;
                shader.info_log = err.to_string();
                shader.translated = None;
            }
        }
    }

    /// Queries a shader parameter (`COMPILE_STATUS`, `DELETE_STATUS`).
    pub fn get_shader_parameter(&mut self, id: ShaderId, pname: u32) -> Option<bool> {
        if self.context_lost {
            return None;
        }
        let Some(shader) = self.shaders.get(&id) else {
            self.push_error(INVALID_VALUE);
            return None;
        };
        match pname {
            COMPILE_STATUS => Some(shader.compiled),
            DELETE_STATUS => Some(false),
            _ => {
                self.push_error(INVALID_ENUM);
                None
            }
        }
    }

    /// Returns the compilation info log of a shader object.
    pub fn get_shader_info_log(&mut self, id: ShaderId) -> Option<String> {
        if self.context_lost {
            return None;
        }
        let Some(shader) = self.shaders.get(&id) else {
            self.push_error(INVALID_VALUE);
            return None;
        };
        Some(shader.info_log.clone())
    }

    /// Returns the translated WGSL for a compiled shader, if available.
    pub fn shader_wgsl(&self, id: ShaderId) -> Option<&str> {
        self.shaders
            .get(&id)
            .and_then(|s| s.translated.as_ref())
            .map(|t| t.wgsl.as_str())
    }

    /// Deletes a shader object.
    pub fn delete_shader(&mut self, id: ShaderId) {
        if self.context_lost {
            return;
        }
        self.shaders.remove(&id);
    }

    // ---- Programs ----------------------------------------------------------

    /// Creates a new shader program object.
    pub fn create_program(&mut self) -> Option<ProgramId> {
        if self.context_lost {
            return None;
        }
        if self.programs.len() >= self.limits.max_programs {
            self.push_error(OUT_OF_MEMORY);
            return None;
        }
        let Some(raw) = self.alloc_id() else {
            self.push_error(OUT_OF_MEMORY);
            return None;
        };
        let id = ProgramId(raw);
        self.programs.insert(
            id,
            ProgramObject {
                vertex_shader: None,
                fragment_shader: None,
                linked: false,
                info_log: String::new(),
                attributes: HashMap::new(),
                uniform_slots: HashMap::new(),
                uniform_values: HashMap::new(),
                vertex_translated: None,
                fragment_translated: None,
            },
        );
        Some(id)
    }

    /// Attaches a shader object to a program.
    pub fn attach_shader(&mut self, program_id: ProgramId, shader_id: ShaderId) {
        if self.context_lost {
            return;
        }
        let Some(stage) = self.shaders.get(&shader_id).map(|s| s.stage) else {
            self.push_error(INVALID_VALUE);
            return;
        };
        let Some(program) = self.programs.get_mut(&program_id) else {
            self.push_error(INVALID_VALUE);
            return;
        };
        match stage {
            ShaderStage::Vertex => {
                if program.vertex_shader.is_some() {
                    self.push_error(INVALID_OPERATION);
                    return;
                }
                program.vertex_shader = Some(shader_id);
            }
            ShaderStage::Fragment => {
                if program.fragment_shader.is_some() {
                    self.push_error(INVALID_OPERATION);
                    return;
                }
                program.fragment_shader = Some(shader_id);
            }
        }
    }

    /// Links the attached vertex and fragment shaders of a program.
    pub fn link_program(&mut self, program_id: ProgramId) {
        if self.context_lost {
            return;
        }
        let Some(prog) = self.programs.get(&program_id) else {
            self.push_error(INVALID_VALUE);
            return;
        };
        let (vs_id, fs_id) = (prog.vertex_shader, prog.fragment_shader);

        let vs = vs_id.and_then(|id| self.shaders.get(&id)).cloned();
        let fs = fs_id.and_then(|id| self.shaders.get(&id)).cloned();

        let Some(prog) = self.programs.get_mut(&program_id) else {
            return;
        };
        let (Some(vs), Some(fs)) = (vs, fs) else {
            prog.linked = false;
            prog.info_log = "program requires both vertex and fragment shaders".to_owned();
            return;
        };
        let (Some(vt), Some(ft)) = (vs.translated, fs.translated) else {
            prog.linked = false;
            prog.info_log = "attached shaders are not compiled".to_owned();
            return;
        };
        if vt.glsl_version != ft.glsl_version {
            prog.linked = false;
            prog.info_log = "vertex and fragment shader GLSL versions must match".to_owned();
            return;
        }

        let mut attributes = HashMap::new();
        for attr in &vt.attributes {
            if attr.slot >= self.limits.max_vertex_attribs {
                prog.linked = false;
                prog.info_log = format!(
                    "attribute `{}` location {} exceeds MAX_VERTEX_ATTRIBS",
                    attr.name, attr.slot
                );
                return;
            }
            attributes.insert(attr.name.clone(), attr.slot);
        }

        let mut uniform_slots = HashMap::new();
        let mut next_u = 0u32;
        for u in vt.uniforms.iter().chain(ft.uniforms.iter()) {
            if !uniform_slots.contains_key(&u.name) {
                uniform_slots.insert(u.name.clone(), next_u);
                next_u += 1;
            }
        }

        prog.linked = true;
        prog.info_log.clear();
        prog.attributes = attributes;
        prog.uniform_slots = uniform_slots;
        prog.uniform_values.clear();
        prog.vertex_translated = Some(vt);
        prog.fragment_translated = Some(ft);
    }

    /// Sets the active program for subsequent draw calls.
    pub fn use_program(&mut self, program_id: Option<ProgramId>) {
        if self.context_lost {
            return;
        }
        let Some(id) = program_id else {
            self.current_program = None;
            return;
        };
        let Some(prog) = self.programs.get(&id) else {
            self.push_error(INVALID_VALUE);
            return;
        };
        if !prog.linked {
            self.push_error(INVALID_OPERATION);
            return;
        }
        self.current_program = Some(id);
    }

    /// Queries a boolean program parameter (`LINK_STATUS`, `VALIDATE_STATUS`, `DELETE_STATUS`).
    pub fn get_program_parameter(&mut self, program_id: ProgramId, pname: u32) -> Option<bool> {
        if self.context_lost {
            return None;
        }
        let Some(prog) = self.programs.get(&program_id) else {
            self.push_error(INVALID_VALUE);
            return None;
        };
        match pname {
            LINK_STATUS | VALIDATE_STATUS => Some(prog.linked),
            DELETE_STATUS => Some(false),
            _ => {
                self.push_error(INVALID_ENUM);
                None
            }
        }
    }

    /// Returns the link info log of a program.
    pub fn get_program_info_log(&mut self, program_id: ProgramId) -> Option<String> {
        if self.context_lost {
            return None;
        }
        let Some(prog) = self.programs.get(&program_id) else {
            self.push_error(INVALID_VALUE);
            return None;
        };
        Some(prog.info_log.clone())
    }

    /// Returns the attribute location for `name`, or `-1` if not found.
    pub fn get_attrib_location(&mut self, program_id: ProgramId, name: &str) -> i32 {
        if self.context_lost {
            return -1;
        }
        let Some(prog) = self.programs.get(&program_id) else {
            self.push_error(INVALID_VALUE);
            return -1;
        };
        if !prog.linked {
            self.push_error(INVALID_OPERATION);
            return -1;
        }
        prog.attributes.get(name).map_or(-1, |&loc| loc as i32)
    }

    /// Returns the uniform location for `name`, or `None` if not found.
    pub fn get_uniform_location(
        &mut self,
        program_id: ProgramId,
        name: &str,
    ) -> Option<UniformLocation> {
        if self.context_lost {
            return None;
        }
        let Some(prog) = self.programs.get(&program_id) else {
            self.push_error(INVALID_VALUE);
            return None;
        };
        if !prog.linked {
            self.push_error(INVALID_OPERATION);
            return None;
        }
        let &index = prog.uniform_slots.get(name)?;
        Some(UniformLocation {
            program: program_id,
            name: name.to_owned(),
            index,
        })
    }

    fn set_uniform(&mut self, loc: &UniformLocation, value: UniformValue) {
        if self.context_lost {
            return;
        }
        if self.current_program != Some(loc.program) {
            self.push_error(INVALID_OPERATION);
            return;
        }
        if let Some(prog) = self.programs.get_mut(&loc.program) {
            prog.uniform_values.insert(loc.name.clone(), value);
        }
    }

    /// Sets a `float` uniform on the active program.
    pub fn uniform1f(&mut self, loc: &UniformLocation, x: f32) {
        self.set_uniform(loc, UniformValue::Float1(x));
    }

    /// Sets a `vec2` uniform on the active program.
    pub fn uniform2f(&mut self, loc: &UniformLocation, x: f32, y: f32) {
        self.set_uniform(loc, UniformValue::Float2([x, y]));
    }

    /// Sets a `vec3` uniform on the active program.
    pub fn uniform3f(&mut self, loc: &UniformLocation, x: f32, y: f32, z: f32) {
        self.set_uniform(loc, UniformValue::Float3([x, y, z]));
    }

    /// Sets a `vec4` uniform on the active program.
    pub fn uniform4f(&mut self, loc: &UniformLocation, x: f32, y: f32, z: f32, w: f32) {
        self.set_uniform(loc, UniformValue::Float4([x, y, z, w]));
    }

    /// Sets an `int` or `sampler2D` uniform on the active program.
    pub fn uniform1i(&mut self, loc: &UniformLocation, x: i32) {
        self.set_uniform(loc, UniformValue::Int1(x));
    }

    /// Sets a `mat4` uniform on the active program (column-major 16 floats).
    pub fn uniform_matrix4fv(&mut self, loc: &UniformLocation, transpose: bool, data: &[f32]) {
        if self.context_lost {
            return;
        }
        if transpose && self.version == WebGlVersion::WebGl1 {
            self.push_error(INVALID_VALUE);
            return;
        }
        if data.len() < 16 {
            self.push_error(INVALID_VALUE);
            return;
        }
        let mut m = [0.0f32; 16];
        if transpose {
            for r in 0..4 {
                for c in 0..4 {
                    m[c * 4 + r] = data[r * 4 + c];
                }
            }
        } else {
            m.copy_from_slice(&data[..16]);
        }
        self.set_uniform(loc, UniformValue::Mat4(m));
    }

    /// Deletes a program object.
    pub fn delete_program(&mut self, program_id: ProgramId) {
        if self.context_lost {
            return;
        }
        if self.current_program == Some(program_id) {
            self.current_program = None;
        }
        self.programs.remove(&program_id);
    }

    // ---- Buffers -----------------------------------------------------------

    /// Creates a new buffer object.
    pub fn create_buffer(&mut self) -> Option<BufferId> {
        if self.context_lost {
            return None;
        }
        if self.buffers.len() >= self.limits.max_buffers {
            self.push_error(OUT_OF_MEMORY);
            return None;
        }
        let Some(raw) = self.alloc_id() else {
            self.push_error(OUT_OF_MEMORY);
            return None;
        };
        let id = BufferId(raw);
        self.buffers.insert(
            id,
            BufferObject {
                data: Vec::new(),
                usage: STATIC_DRAW,
            },
        );
        Some(id)
    }

    fn active_vao_mut(&mut self) -> &mut VertexArrayObject {
        if let Some(vao_id) = self.bound_vao {
            if self.vaos.contains_key(&vao_id) {
                return self.vaos.get_mut(&vao_id).expect("checked key");
            }
        }
        &mut self.default_vao
    }

    fn active_vao(&self) -> &VertexArrayObject {
        if let Some(vao_id) = self.bound_vao {
            if let Some(vao) = self.vaos.get(&vao_id) {
                return vao;
            }
        }
        &self.default_vao
    }

    /// Binds a buffer object to `ARRAY_BUFFER` or `ELEMENT_ARRAY_BUFFER`.
    pub fn bind_buffer(&mut self, target: u32, buffer_id: Option<BufferId>) {
        if self.context_lost {
            return;
        }
        if let Some(id) = buffer_id {
            if !self.buffers.contains_key(&id) {
                self.push_error(INVALID_OPERATION);
                return;
            }
        }
        match target {
            ARRAY_BUFFER => self.bound_array_buffer = buffer_id,
            ELEMENT_ARRAY_BUFFER => self.active_vao_mut().element_array_buffer = buffer_id,
            _ => self.push_error(INVALID_ENUM),
        }
    }

    fn bound_buffer_for_target(&self, target: u32) -> Result<Option<BufferId>, u32> {
        match target {
            ARRAY_BUFFER => Ok(self.bound_array_buffer),
            ELEMENT_ARRAY_BUFFER => Ok(self.active_vao().element_array_buffer),
            _ => Err(INVALID_ENUM),
        }
    }

    /// Allocates and initializes the currently bound buffer's data store.
    /// Preserves existing data atomically if the buffer byte budget is exceeded.
    pub fn buffer_data(&mut self, target: u32, data: &[u8], usage: u32) {
        if self.context_lost {
            return;
        }
        if !matches!(usage, STATIC_DRAW | DYNAMIC_DRAW | STREAM_DRAW) {
            self.push_error(INVALID_ENUM);
            return;
        }
        let bound = match self.bound_buffer_for_target(target) {
            Ok(Some(id)) => id,
            Ok(None) => {
                self.push_error(INVALID_OPERATION);
                return;
            }
            Err(code) => {
                self.push_error(code);
                return;
            }
        };
        let Some(old_len) = self.buffers.get(&bound).map(|b| b.data.len()) else {
            self.push_error(INVALID_OPERATION);
            return;
        };
        let new_total = match self
            .total_buffer_bytes
            .checked_sub(old_len)
            .and_then(|base| base.checked_add(data.len()))
        {
            Some(t) if t <= self.limits.max_buffer_bytes => t,
            _ => {
                self.push_error(OUT_OF_MEMORY);
                return;
            }
        };
        if let Some(buf) = self.buffers.get_mut(&bound) {
            buf.data = data.to_vec();
            buf.usage = usage;
            self.total_buffer_bytes = new_total;
        }
    }

    /// Updates a subset of the currently bound buffer's data store.
    pub fn buffer_sub_data(&mut self, target: u32, offset: usize, data: &[u8]) {
        if self.context_lost {
            return;
        }
        let bound = match self.bound_buffer_for_target(target) {
            Ok(Some(id)) => id,
            Ok(None) => {
                self.push_error(INVALID_OPERATION);
                return;
            }
            Err(code) => {
                self.push_error(code);
                return;
            }
        };
        let Some(buf) = self.buffers.get_mut(&bound) else {
            self.push_error(INVALID_OPERATION);
            return;
        };
        let Some(end) = offset.checked_add(data.len()) else {
            self.push_error(INVALID_VALUE);
            return;
        };
        if end > buf.data.len() {
            self.push_error(INVALID_VALUE);
            return;
        }
        buf.data[offset..end].copy_from_slice(data);
    }

    /// Deletes a buffer object and releases its byte budget.
    pub fn delete_buffer(&mut self, id: BufferId) {
        if self.context_lost {
            return;
        }
        if let Some(buf) = self.buffers.remove(&id) {
            self.total_buffer_bytes = self.total_buffer_bytes.saturating_sub(buf.data.len());
        }
        if self.bound_array_buffer == Some(id) {
            self.bound_array_buffer = None;
        }
        if self.default_vao.element_array_buffer == Some(id) {
            self.default_vao.element_array_buffer = None;
        }
        for vao in self.vaos.values_mut() {
            if vao.element_array_buffer == Some(id) {
                vao.element_array_buffer = None;
            }
        }
    }

    // ---- Vertex Array Objects & Attributes ---------------------------------

    /// Creates a new Vertex Array Object (WebGL 2).
    pub fn create_vertex_array(&mut self) -> Option<VertexArrayId> {
        if self.context_lost {
            return None;
        }
        if self.version != WebGlVersion::WebGl2 {
            self.push_error(INVALID_OPERATION);
            return None;
        }
        if self.vaos.len() >= self.limits.max_vertex_arrays {
            self.push_error(OUT_OF_MEMORY);
            return None;
        }
        let Some(raw) = self.alloc_id() else {
            self.push_error(OUT_OF_MEMORY);
            return None;
        };
        let id = VertexArrayId(raw);
        self.vaos
            .insert(id, VertexArrayObject::new(self.limits.max_vertex_attribs));
        Some(id)
    }

    /// Binds a Vertex Array Object (WebGL 2). Pass `None` to bind the default VAO.
    pub fn bind_vertex_array(&mut self, vao_id: Option<VertexArrayId>) {
        if self.context_lost {
            return;
        }
        if self.version != WebGlVersion::WebGl2 {
            self.push_error(INVALID_OPERATION);
            return;
        }
        if let Some(id) = vao_id {
            if !self.vaos.contains_key(&id) {
                self.push_error(INVALID_OPERATION);
                return;
            }
        }
        self.bound_vao = vao_id;
    }

    /// Deletes a Vertex Array Object (WebGL 2).
    pub fn delete_vertex_array(&mut self, id: VertexArrayId) {
        if self.context_lost {
            return;
        }
        if self.bound_vao == Some(id) {
            self.bound_vao = None;
        }
        self.vaos.remove(&id);
    }

    /// Returns `true` if `id` is a live Vertex Array Object.
    pub fn is_vertex_array(&self, id: VertexArrayId) -> bool {
        !self.context_lost && self.vaos.contains_key(&id)
    }

    /// Enables the generic vertex attribute array at `index`.
    pub fn enable_vertex_attrib_array(&mut self, index: u32) {
        if self.context_lost {
            return;
        }
        if index >= self.limits.max_vertex_attribs {
            self.push_error(INVALID_VALUE);
            return;
        }
        self.active_vao_mut().attribs[index as usize].enabled = true;
    }

    /// Disables the generic vertex attribute array at `index`.
    pub fn disable_vertex_attrib_array(&mut self, index: u32) {
        if self.context_lost {
            return;
        }
        if index >= self.limits.max_vertex_attribs {
            self.push_error(INVALID_VALUE);
            return;
        }
        self.active_vao_mut().attribs[index as usize].enabled = false;
    }

    /// Configures a generic vertex attribute array pointer on the active VAO.
    pub fn vertex_attrib_pointer(
        &mut self,
        index: u32,
        size: i32,
        data_type: u32,
        normalized: bool,
        stride: i32,
        offset: usize,
    ) {
        if self.context_lost {
            return;
        }
        if index >= self.limits.max_vertex_attribs
            || !(1..=4).contains(&size)
            || !(0..=255).contains(&stride)
        {
            self.push_error(INVALID_VALUE);
            return;
        }
        if !matches!(
            data_type,
            BYTE | UNSIGNED_BYTE | SHORT | UNSIGNED_SHORT | FLOAT
        ) {
            self.push_error(INVALID_ENUM);
            return;
        }
        let bound_buf = self.bound_array_buffer;
        if bound_buf.is_none() && offset != 0 {
            self.push_error(INVALID_OPERATION);
            return;
        }
        let attrib = &mut self.active_vao_mut().attribs[index as usize];
        attrib.buffer = bound_buf;
        attrib.size = size as u32;
        attrib.data_type = data_type;
        attrib.normalized = normalized;
        attrib.stride = stride as usize;
        attrib.offset = offset;
    }

    // ---- Textures ----------------------------------------------------------

    /// Creates a new texture object.
    pub fn create_texture(&mut self) -> Option<TextureId> {
        if self.context_lost {
            return None;
        }
        if self.textures.len() >= self.limits.max_textures {
            self.push_error(OUT_OF_MEMORY);
            return None;
        }
        let Some(raw) = self.alloc_id() else {
            self.push_error(OUT_OF_MEMORY);
            return None;
        };
        let id = TextureId(raw);
        self.textures.insert(id, TextureObject::new());
        Some(id)
    }

    /// Selects the active texture unit (`TEXTURE0 + i`).
    pub fn active_texture(&mut self, unit: u32) {
        if self.context_lost {
            return;
        }
        if !(TEXTURE0..TEXTURE0 + 16).contains(&unit) {
            self.push_error(INVALID_ENUM);
            return;
        }
        self.active_texture_unit = unit - TEXTURE0;
    }

    /// Binds a 2D texture to the active texture unit.
    pub fn bind_texture(&mut self, target: u32, texture_id: Option<TextureId>) {
        if self.context_lost {
            return;
        }
        if target != TEXTURE_2D {
            self.push_error(INVALID_ENUM);
            return;
        }
        if let Some(id) = texture_id {
            if !self.textures.contains_key(&id) {
                self.push_error(INVALID_OPERATION);
                return;
            }
        }
        self.bound_textures_2d[self.active_texture_unit as usize] = texture_id;
    }

    /// Uploads RGBA8 image data (or allocates zeroed storage when `pixels` is
    /// `None`) for the currently bound 2D texture. Preserves previous data
    /// atomically on limit failure.
    #[allow(
        clippy::too_many_arguments,
        reason = "matches standard WebGL texImage2D parameter signature"
    )]
    pub fn tex_image_2d(
        &mut self,
        target: u32,
        level: i32,
        internal_format: u32,
        width: i32,
        height: i32,
        border: i32,
        format: u32,
        pixel_type: u32,
        pixels: Option<&[u8]>,
    ) {
        if self.context_lost {
            return;
        }
        if target != TEXTURE_2D {
            self.push_error(INVALID_ENUM);
            return;
        }
        if level < 0 || border != 0 || width < 0 || height < 0 {
            self.push_error(INVALID_VALUE);
            return;
        }
        if !matches!(internal_format, RGBA | RGB) || format != internal_format {
            self.push_error(INVALID_ENUM);
            return;
        }
        if pixel_type != UNSIGNED_BYTE {
            self.push_error(INVALID_ENUM);
            return;
        }
        let w = width as u32;
        let h = height as u32;
        if w > self.limits.max_texture_dim || h > self.limits.max_texture_dim {
            self.push_error(INVALID_VALUE);
            return;
        }
        let Some(tex_id) = self.bound_textures_2d[self.active_texture_unit as usize] else {
            self.push_error(INVALID_OPERATION);
            return;
        };
        let Some(texel_count) = (w as usize).checked_mul(h as usize) else {
            self.push_error(OUT_OF_MEMORY);
            return;
        };
        let Some(rgba_bytes) = texel_count.checked_mul(4) else {
            self.push_error(OUT_OF_MEMORY);
            return;
        };
        let old_len = self.textures.get(&tex_id).map_or(0, |t| t.pixels.len());
        let new_total = match self
            .total_texture_bytes
            .checked_sub(old_len)
            .and_then(|base| base.checked_add(rgba_bytes))
        {
            Some(t) if t <= self.limits.max_texture_bytes => t,
            _ => {
                self.push_error(OUT_OF_MEMORY);
                return;
            }
        };

        let src_bpp = if format == RGBA { 4usize } else { 3usize };
        let Some(expected_src_bytes) = texel_count.checked_mul(src_bpp) else {
            self.push_error(OUT_OF_MEMORY);
            return;
        };
        let mut rgba = vec![0u8; rgba_bytes];
        if let Some(src) = pixels {
            if src.len() < expected_src_bytes {
                self.push_error(INVALID_OPERATION);
                return;
            }
            if format == RGBA {
                rgba.copy_from_slice(&src[..rgba_bytes]);
            } else {
                for i in 0..texel_count {
                    rgba[i * 4] = src[i * 3];
                    rgba[i * 4 + 1] = src[i * 3 + 1];
                    rgba[i * 4 + 2] = src[i * 3 + 2];
                    rgba[i * 4 + 3] = 255;
                }
            }
        }

        if let Some(tex) = self.textures.get_mut(&tex_id) {
            tex.width = w;
            tex.height = h;
            tex.pixels = rgba;
            self.total_texture_bytes = new_total;
        }
    }

    /// Sets an integer texture parameter on the currently bound 2D texture.
    pub fn tex_parameteri(&mut self, target: u32, pname: u32, param: i32) {
        if self.context_lost {
            return;
        }
        if target != TEXTURE_2D {
            self.push_error(INVALID_ENUM);
            return;
        }
        let Some(tex_id) = self.bound_textures_2d[self.active_texture_unit as usize] else {
            self.push_error(INVALID_OPERATION);
            return;
        };
        let Some(tex) = self.textures.get_mut(&tex_id) else {
            self.push_error(INVALID_OPERATION);
            return;
        };
        let val = param as u32;
        match pname {
            TEXTURE_MIN_FILTER => {
                if !matches!(val, NEAREST | LINEAR) {
                    self.push_error(INVALID_ENUM);
                    return;
                }
                tex.min_filter = val;
            }
            TEXTURE_MAG_FILTER => {
                if !matches!(val, NEAREST | LINEAR) {
                    self.push_error(INVALID_ENUM);
                    return;
                }
                tex.mag_filter = val;
            }
            TEXTURE_WRAP_S => {
                if !matches!(val, REPEAT | CLAMP_TO_EDGE | MIRRORED_REPEAT) {
                    self.push_error(INVALID_ENUM);
                    return;
                }
                tex.wrap_s = val;
            }
            TEXTURE_WRAP_T => {
                if !matches!(val, REPEAT | CLAMP_TO_EDGE | MIRRORED_REPEAT) {
                    self.push_error(INVALID_ENUM);
                    return;
                }
                tex.wrap_t = val;
            }
            _ => self.push_error(INVALID_ENUM),
        }
    }

    /// Deletes a texture object and releases its byte budget.
    pub fn delete_texture(&mut self, id: TextureId) {
        if self.context_lost {
            return;
        }
        if let Some(tex) = self.textures.remove(&id) {
            self.total_texture_bytes = self.total_texture_bytes.saturating_sub(tex.pixels.len());
        }
        for slot in &mut self.bound_textures_2d {
            if *slot == Some(id) {
                *slot = None;
            }
        }
        for fbo in self.framebuffers.values_mut() {
            if fbo.color_attachment == Some(id) {
                fbo.color_attachment = None;
            }
        }
    }

    // ---- Framebuffers ------------------------------------------------------

    /// Creates a new framebuffer object.
    pub fn create_framebuffer(&mut self) -> Option<FramebufferId> {
        if self.context_lost {
            return None;
        }
        if self.framebuffers.len() >= self.limits.max_framebuffers {
            self.push_error(OUT_OF_MEMORY);
            return None;
        }
        let Some(raw) = self.alloc_id() else {
            self.push_error(OUT_OF_MEMORY);
            return None;
        };
        let id = FramebufferId(raw);
        self.framebuffers.insert(
            id,
            FramebufferObject {
                color_attachment: None,
                depth_buffer: Vec::new(),
                depth_width: 0,
                depth_height: 0,
            },
        );
        Some(id)
    }

    /// Binds a framebuffer object (or `None` for the default drawing buffer).
    pub fn bind_framebuffer(&mut self, target: u32, framebuffer_id: Option<FramebufferId>) {
        if self.context_lost {
            return;
        }
        if target != FRAMEBUFFER {
            self.push_error(INVALID_ENUM);
            return;
        }
        if let Some(id) = framebuffer_id {
            if !self.framebuffers.contains_key(&id) {
                self.push_error(INVALID_OPERATION);
                return;
            }
        }
        self.bound_framebuffer = framebuffer_id;
    }

    /// Attaches a 2D texture to the currently bound framebuffer.
    pub fn framebuffer_texture_2d(
        &mut self,
        target: u32,
        attachment: u32,
        textarget: u32,
        texture: Option<TextureId>,
        level: i32,
    ) {
        if self.context_lost {
            return;
        }
        if target != FRAMEBUFFER || attachment != COLOR_ATTACHMENT0 || textarget != TEXTURE_2D {
            self.push_error(INVALID_ENUM);
            return;
        }
        if level != 0 {
            self.push_error(INVALID_VALUE);
            return;
        }
        let Some(fbo_id) = self.bound_framebuffer else {
            self.push_error(INVALID_OPERATION);
            return;
        };
        if let Some(tid) = texture {
            if !self.textures.contains_key(&tid) {
                self.push_error(INVALID_OPERATION);
                return;
            }
        }
        if let Some(fbo) = self.framebuffers.get_mut(&fbo_id) {
            fbo.color_attachment = texture;
        }
    }

    /// Checks the completeness status of the currently bound framebuffer.
    pub fn check_framebuffer_status(&mut self, target: u32) -> u32 {
        if self.context_lost {
            return 0;
        }
        if target != FRAMEBUFFER {
            self.push_error(INVALID_ENUM);
            return 0;
        }
        let Some(fbo_id) = self.bound_framebuffer else {
            return FRAMEBUFFER_COMPLETE;
        };
        let Some(fbo) = self.framebuffers.get(&fbo_id) else {
            return FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT;
        };
        let Some(tid) = fbo.color_attachment else {
            return FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT;
        };
        let Some(tex) = self.textures.get(&tid) else {
            return FRAMEBUFFER_INCOMPLETE_ATTACHMENT;
        };
        if tex.width == 0 || tex.height == 0 {
            return FRAMEBUFFER_INCOMPLETE_ATTACHMENT;
        }
        FRAMEBUFFER_COMPLETE
    }

    /// Deletes a framebuffer object.
    pub fn delete_framebuffer(&mut self, id: FramebufferId) {
        if self.context_lost {
            return;
        }
        if self.bound_framebuffer == Some(id) {
            self.bound_framebuffer = None;
        }
        self.framebuffers.remove(&id);
    }

    // ---- Clearing, Drawing & Pixel Readback --------------------------------

    fn active_target_dims(&self) -> Option<(u32, u32)> {
        if let Some(fbo_id) = self.bound_framebuffer {
            let fbo = self.framebuffers.get(&fbo_id)?;
            let tid = fbo.color_attachment?;
            let tex = self.textures.get(&tid)?;
            if tex.width == 0 || tex.height == 0 {
                return None;
            }
            Some((tex.width, tex.height))
        } else {
            Some((self.width, self.height))
        }
    }

    fn ensure_fbo_depth(&mut self, fbo_id: FramebufferId, w: u32, h: u32) {
        if let Some(fbo) = self.framebuffers.get_mut(&fbo_id) {
            if fbo.depth_width != w || fbo.depth_height != h {
                let count = (w as usize).saturating_mul(h as usize);
                fbo.depth_buffer = vec![1.0f32; count];
                fbo.depth_width = w;
                fbo.depth_height = h;
            }
        }
    }

    /// Clears the specified buffers (`COLOR_BUFFER_BIT`, `DEPTH_BUFFER_BIT`),
    /// respecting the scissor box when `SCISSOR_TEST` is enabled.
    pub fn clear(&mut self, mask: u32) {
        if self.context_lost {
            return;
        }
        if mask & !(COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT | STENCIL_BUFFER_BIT) != 0 {
            self.push_error(INVALID_VALUE);
            return;
        }
        let Some((w, h)) = self.active_target_dims() else {
            self.push_error(INVALID_FRAMEBUFFER_OPERATION);
            return;
        };
        if let Some(fbo_id) = self.bound_framebuffer {
            self.ensure_fbo_depth(fbo_id, w, h);
        }

        let (min_x, max_x, min_y, max_y) = if self.scissor_test {
            clamp_rect(self.scissor, w, h)
        } else {
            (0, w, 0, h)
        };

        let clear_rgba = [
            float_to_u8(self.clear_color[0]),
            float_to_u8(self.clear_color[1]),
            float_to_u8(self.clear_color[2]),
            float_to_u8(self.clear_color[3]),
        ];
        let clear_d = self.clear_depth;

        if let Some(fbo_id) = self.bound_framebuffer {
            let tid = self
                .framebuffers
                .get(&fbo_id)
                .and_then(|f| f.color_attachment);
            if mask & COLOR_BUFFER_BIT != 0 {
                if let Some(tid) = tid {
                    if let Some(tex) = self.textures.get_mut(&tid) {
                        for y in min_y..max_y {
                            for x in min_x..max_x {
                                let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
                                if idx + 4 <= tex.pixels.len() {
                                    tex.pixels[idx..idx + 4].copy_from_slice(&clear_rgba);
                                }
                            }
                        }
                    }
                }
            }
            if mask & DEPTH_BUFFER_BIT != 0 {
                if let Some(fbo) = self.framebuffers.get_mut(&fbo_id) {
                    for y in min_y..max_y {
                        for x in min_x..max_x {
                            let idx = (y as usize) * (w as usize) + (x as usize);
                            if idx < fbo.depth_buffer.len() {
                                fbo.depth_buffer[idx] = clear_d;
                            }
                        }
                    }
                }
            }
        } else {
            for y in min_y..max_y {
                for x in min_x..max_x {
                    let p = (y as usize) * (w as usize) + (x as usize);
                    if mask & COLOR_BUFFER_BIT != 0 {
                        let idx = p * 4;
                        self.color_buffer[idx..idx + 4].copy_from_slice(&clear_rgba);
                    }
                    if mask & DEPTH_BUFFER_BIT != 0 {
                        self.depth_buffer[p] = clear_d;
                    }
                }
            }
        }
    }

    /// Renders primitives from array data (`POINTS`, `LINES`, `TRIANGLES`,
    /// `TRIANGLE_STRIP`, `TRIANGLE_FAN`).
    pub fn draw_arrays(&mut self, mode: u32, first: i32, count: i32) {
        if self.context_lost {
            return;
        }
        if !is_valid_draw_mode(mode) {
            self.push_error(INVALID_ENUM);
            return;
        }
        if first < 0 || count < 0 {
            self.push_error(INVALID_VALUE);
            return;
        }
        let count_usize = count as usize;
        if count_usize > self.limits.max_draw_vertices {
            self.push_error(OUT_OF_MEMORY);
            return;
        }
        if count_usize == 0 {
            return;
        }
        let Some(first_u32) = u32::try_from(first).ok() else {
            self.push_error(INVALID_VALUE);
            return;
        };
        let mut indices = Vec::with_capacity(count_usize);
        for i in 0..count_usize {
            let Some(v) = first_u32.checked_add(i as u32) else {
                self.push_error(INVALID_VALUE);
                return;
            };
            indices.push(v);
        }
        self.execute_draw(mode, &indices);
    }

    /// Renders primitives from indexed element buffer data.
    pub fn draw_elements(&mut self, mode: u32, count: i32, index_type: u32, offset: usize) {
        if self.context_lost {
            return;
        }
        if !is_valid_draw_mode(mode) {
            self.push_error(INVALID_ENUM);
            return;
        }
        let elem_size = match index_type {
            UNSIGNED_BYTE => 1usize,
            UNSIGNED_SHORT => 2usize,
            UNSIGNED_INT if self.version == WebGlVersion::WebGl2 => 4usize,
            _ => {
                self.push_error(INVALID_ENUM);
                return;
            }
        };
        if count < 0 {
            self.push_error(INVALID_VALUE);
            return;
        }
        let count_usize = count as usize;
        if count_usize > self.limits.max_draw_vertices {
            self.push_error(OUT_OF_MEMORY);
            return;
        }
        if count_usize == 0 {
            return;
        }
        let Some(ebo_id) = self.active_vao().element_array_buffer else {
            self.push_error(INVALID_OPERATION);
            return;
        };
        let Some(ebo) = self.buffers.get(&ebo_id) else {
            self.push_error(INVALID_OPERATION);
            return;
        };
        let Some(byte_len) = count_usize.checked_mul(elem_size) else {
            self.push_error(INVALID_VALUE);
            return;
        };
        let Some(end) = offset.checked_add(byte_len) else {
            self.push_error(INVALID_VALUE);
            return;
        };
        if end > ebo.data.len() {
            self.push_error(INVALID_OPERATION);
            return;
        }
        let mut indices = Vec::with_capacity(count_usize);
        for i in 0..count_usize {
            let base = offset + i * elem_size;
            let idx = match index_type {
                UNSIGNED_BYTE => u32::from(ebo.data[base]),
                UNSIGNED_SHORT => {
                    u32::from(u16::from_le_bytes([ebo.data[base], ebo.data[base + 1]]))
                }
                UNSIGNED_INT => u32::from_le_bytes([
                    ebo.data[base],
                    ebo.data[base + 1],
                    ebo.data[base + 2],
                    ebo.data[base + 3],
                ]),
                _ => 0,
            };
            indices.push(idx);
        }
        self.execute_draw(mode, &indices);
    }

    fn execute_draw(&mut self, mode: u32, indices: &[u32]) {
        let Some((fb_w, fb_h)) = self.active_target_dims() else {
            self.push_error(INVALID_FRAMEBUFFER_OPERATION);
            return;
        };
        let Some(prog_id) = self.current_program else {
            self.push_error(INVALID_OPERATION);
            return;
        };
        let Some(prog) = self.programs.get(&prog_id).cloned() else {
            self.push_error(INVALID_OPERATION);
            return;
        };
        if !prog.linked {
            self.push_error(INVALID_OPERATION);
            return;
        }
        if let Some(fbo_id) = self.bound_framebuffer {
            self.ensure_fbo_depth(fbo_id, fb_w, fb_h);
        }

        // Identify position attribute and optional color attribute.
        let vao = self.active_vao().clone();
        let pos_loc = find_attrib_slot(&prog, &["a_position", "aPosition", "position", "pos"])
            .or_else(|| vao.attribs.iter().position(|a| a.enabled).map(|p| p as u32));
        let color_loc = find_attrib_slot(&prog, &["a_color", "aColor", "color"]);

        // Identify optional mat4 transform uniform.
        let transform_mat = prog.uniform_values.values().find_map(|v| match *v {
            UniformValue::Mat4(m) => Some(m),
            _ => None,
        });

        // Determine base fragment color from shader / uniforms.
        let uniform_color = prog.uniform_values.values().find_map(|v| match *v {
            UniformValue::Float4(c) => Some(c),
            _ => None,
        });
        let frag_meta = prog.fragment_translated.as_ref();
        let fallback_color = if let Some(meta) = frag_meta {
            if let Some(c) = meta.constant_frag_color {
                if !meta.uses_uniform_color && !meta.uses_varying_color {
                    c
                } else {
                    uniform_color.unwrap_or(c)
                }
            } else {
                uniform_color.unwrap_or([1.0, 1.0, 1.0, 1.0])
            }
        } else {
            uniform_color.unwrap_or([1.0, 1.0, 1.0, 1.0])
        };

        let sample_tex_color = if frag_meta.is_some_and(|m| m.uses_texture_sample) {
            let unit = prog
                .uniform_values
                .values()
                .find_map(|v| match *v {
                    UniformValue::Int1(u) if (0..16).contains(&u) => Some(u as usize),
                    _ => None,
                })
                .unwrap_or(self.active_texture_unit as usize);
            self.bound_textures_2d[unit]
                .and_then(|tid| self.textures.get(&tid))
                .and_then(|tex| {
                    if tex.pixels.len() >= 4 {
                        Some([
                            f32::from(tex.pixels[0]) / 255.0,
                            f32::from(tex.pixels[1]) / 255.0,
                            f32::from(tex.pixels[2]) / 255.0,
                            f32::from(tex.pixels[3]) / 255.0,
                        ])
                    } else {
                        None
                    }
                })
        } else {
            None
        };

        let fetch_vertex = |v_idx: u32| -> ([f32; 4], [f32; 4]) {
            let mut pos = if let Some(slot) = pos_loc {
                read_attrib_vec4(&vao.attribs[slot as usize], &self.buffers, v_idx)
            } else {
                [0.0, 0.0, 0.0, 1.0]
            };
            if let Some(m) = transform_mat {
                pos = mul_mat4_vec4(&m, pos);
            }
            let col = if let Some(slot) = color_loc {
                let attr = &vao.attribs[slot as usize];
                if attr.enabled {
                    read_attrib_vec4(attr, &self.buffers, v_idx)
                } else {
                    sample_tex_color.unwrap_or(fallback_color)
                }
            } else {
                sample_tex_color.unwrap_or(fallback_color)
            };
            (pos, col)
        };

        // Pre-fetch vertices for the draw call.
        let mut verts: Vec<([f32; 4], [f32; 4])> = Vec::with_capacity(indices.len());
        for &idx in indices {
            verts.push(fetch_vertex(idx));
        }

        let vp = self.viewport;
        let clip_rect = if self.scissor_test {
            intersect_rects(
                clamp_rect(vp, fb_w, fb_h),
                clamp_rect(self.scissor, fb_w, fb_h),
            )
        } else {
            clamp_rect(vp, fb_w, fb_h)
        };

        let to_screen = |clip: [f32; 4]| -> Option<[f32; 3]> {
            if clip[3].abs() < 1e-12 {
                return None;
            }
            let inv_w = 1.0 / clip[3];
            let ndc_x = clip[0] * inv_w;
            let ndc_y = clip[1] * inv_w;
            let ndc_z = clip[2] * inv_w;
            let sx = vp[0] as f32 + (ndc_x * 0.5 + 0.5) * vp[2] as f32;
            let sy = vp[1] as f32 + (ndc_y * 0.5 + 0.5) * vp[3] as f32;
            let depth = (ndc_z * 0.5 + 0.5).clamp(0.0, 1.0);
            Some([sx, sy, depth])
        };

        match mode {
            POINTS => {
                for &(pos, col) in &verts {
                    if let Some([sx, sy, depth]) = to_screen(pos) {
                        let px = sx.floor() as i32;
                        let py = sy.floor() as i32;
                        if px >= clip_rect.0 as i32
                            && px < clip_rect.1 as i32
                            && py >= clip_rect.2 as i32
                            && py < clip_rect.3 as i32
                        {
                            self.shade_pixel(fb_w, px as u32, py as u32, depth, col);
                        }
                    }
                }
            }
            LINES | LINE_STRIP | LINE_LOOP => {
                let mut segments: Vec<(usize, usize)> = Vec::new();
                if mode == LINES {
                    let mut i = 0;
                    while i + 1 < verts.len() {
                        segments.push((i, i + 1));
                        i += 2;
                    }
                } else {
                    for i in 0..verts.len().saturating_sub(1) {
                        segments.push((i, i + 1));
                    }
                    if mode == LINE_LOOP && verts.len() >= 2 {
                        segments.push((verts.len() - 1, 0));
                    }
                }
                for (i0, i1) in segments {
                    let (Some(s0), Some(s1)) = (to_screen(verts[i0].0), to_screen(verts[i1].0))
                    else {
                        continue;
                    };
                    let dx = s1[0] - s0[0];
                    let dy = s1[1] - s0[1];
                    let steps = dx
                        .abs()
                        .max(dy.abs())
                        .ceil()
                        .clamp(1.0, (fb_w + fb_h) as f32) as u32;
                    for step in 0..=steps {
                        let t = step as f32 / steps as f32;
                        let px = (s0[0] + dx * t).floor() as i32;
                        let py = (s0[1] + dy * t).floor() as i32;
                        let depth = s0[2] + (s1[2] - s0[2]) * t;
                        if px >= clip_rect.0 as i32
                            && px < clip_rect.1 as i32
                            && py >= clip_rect.2 as i32
                            && py < clip_rect.3 as i32
                        {
                            let col = lerp_vec4(verts[i0].1, verts[i1].1, t);
                            self.shade_pixel(fb_w, px as u32, py as u32, depth, col);
                        }
                    }
                }
            }
            TRIANGLES | TRIANGLE_STRIP | TRIANGLE_FAN => {
                let mut tris: Vec<(usize, usize, usize)> = Vec::new();
                if mode == TRIANGLES {
                    let mut i = 0;
                    while i + 2 < verts.len() {
                        tris.push((i, i + 1, i + 2));
                        i += 3;
                    }
                } else if mode == TRIANGLE_STRIP {
                    for i in 0..verts.len().saturating_sub(2) {
                        if i % 2 == 0 {
                            tris.push((i, i + 1, i + 2));
                        } else {
                            tris.push((i + 1, i, i + 2));
                        }
                    }
                } else if mode == TRIANGLE_FAN {
                    for i in 1..verts.len().saturating_sub(1) {
                        tris.push((0, i, i + 1));
                    }
                }

                for (i0, i1, i2) in tris {
                    let (Some(v0), Some(v1), Some(v2)) = (
                        to_screen(verts[i0].0),
                        to_screen(verts[i1].0),
                        to_screen(verts[i2].0),
                    ) else {
                        continue;
                    };
                    let area = edge_fn(v0, v1, v2[0], v2[1]);
                    if area.abs() < 1e-6 {
                        continue;
                    }
                    if self.cull_face {
                        let is_front = if self.front_face == CCW {
                            area > 0.0
                        } else {
                            area < 0.0
                        };
                        let cull = match self.cull_face_mode {
                            FRONT => is_front,
                            BACK => !is_front,
                            FRONT_AND_BACK => true,
                            _ => false,
                        };
                        if cull {
                            continue;
                        }
                    }

                    let min_x = v0[0].min(v1[0]).min(v2[0]).floor().max(clip_rect.0 as f32) as u32;
                    let max_x = v0[0].max(v1[0]).max(v2[0]).ceil().min(clip_rect.1 as f32) as u32;
                    let min_y = v0[1].min(v1[1]).min(v2[1]).floor().max(clip_rect.2 as f32) as u32;
                    let max_y = v0[1].max(v1[1]).max(v2[1]).ceil().min(clip_rect.3 as f32) as u32;

                    if min_x >= max_x || min_y >= max_y {
                        continue;
                    }

                    let inv_area = 1.0 / area;
                    let c0 = verts[i0].1;
                    let c1 = verts[i1].1;
                    let c2 = verts[i2].1;

                    for py in min_y..max_y {
                        let cy = py as f32 + 0.5;
                        for px in min_x..max_x {
                            let cx = px as f32 + 0.5;
                            let w0 = edge_fn(v1, v2, cx, cy) * inv_area;
                            let w1 = edge_fn(v2, v0, cx, cy) * inv_area;
                            let w2 = edge_fn(v0, v1, cx, cy) * inv_area;
                            if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                                let depth = w0 * v0[2] + w1 * v1[2] + w2 * v2[2];
                                let col = [
                                    w0 * c0[0] + w1 * c1[0] + w2 * c2[0],
                                    w0 * c0[1] + w1 * c1[1] + w2 * c2[1],
                                    w0 * c0[2] + w1 * c1[2] + w2 * c2[2],
                                    w0 * c0[3] + w1 * c1[3] + w2 * c2[3],
                                ];
                                self.shade_pixel(fb_w, px, py, depth, col);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn shade_pixel(&mut self, fb_w: u32, x: u32, y: u32, depth: f32, src: [f32; 4]) {
        let p_idx = (y as usize) * (fb_w as usize) + (x as usize);
        let c_idx = p_idx * 4;

        let depth_test = self.depth_test;
        let depth_func = self.depth_func;
        let blend = self.blend;
        let blend_src = self.blend_src;
        let blend_dst = self.blend_dst;

        if let Some(fbo_id) = self.bound_framebuffer {
            if depth_test {
                let stored = self
                    .framebuffers
                    .get(&fbo_id)
                    .and_then(|f| f.depth_buffer.get(p_idx).copied())
                    .unwrap_or(1.0);
                if !passes_depth_test(depth, stored, depth_func) {
                    return;
                }
                if let Some(fbo) = self.framebuffers.get_mut(&fbo_id) {
                    if p_idx < fbo.depth_buffer.len() {
                        fbo.depth_buffer[p_idx] = depth;
                    }
                }
            }
            let tid = self
                .framebuffers
                .get(&fbo_id)
                .and_then(|f| f.color_attachment);
            if let Some(tid) = tid {
                if let Some(tex) = self.textures.get_mut(&tid) {
                    if c_idx + 4 <= tex.pixels.len() {
                        let out = if blend {
                            let dst = [
                                f32::from(tex.pixels[c_idx]) / 255.0,
                                f32::from(tex.pixels[c_idx + 1]) / 255.0,
                                f32::from(tex.pixels[c_idx + 2]) / 255.0,
                                f32::from(tex.pixels[c_idx + 3]) / 255.0,
                            ];
                            blend_rgba(src, dst, blend_src, blend_dst)
                        } else {
                            src
                        };
                        tex.pixels[c_idx] = float_to_u8(out[0]);
                        tex.pixels[c_idx + 1] = float_to_u8(out[1]);
                        tex.pixels[c_idx + 2] = float_to_u8(out[2]);
                        tex.pixels[c_idx + 3] = float_to_u8(out[3]);
                    }
                }
            }
        } else {
            if depth_test {
                let stored = self.depth_buffer[p_idx];
                if !passes_depth_test(depth, stored, depth_func) {
                    return;
                }
                self.depth_buffer[p_idx] = depth;
            }
            let out = if blend {
                let dst = [
                    f32::from(self.color_buffer[c_idx]) / 255.0,
                    f32::from(self.color_buffer[c_idx + 1]) / 255.0,
                    f32::from(self.color_buffer[c_idx + 2]) / 255.0,
                    f32::from(self.color_buffer[c_idx + 3]) / 255.0,
                ];
                blend_rgba(src, dst, blend_src, blend_dst)
            } else {
                src
            };
            self.color_buffer[c_idx] = float_to_u8(out[0]);
            self.color_buffer[c_idx + 1] = float_to_u8(out[1]);
            self.color_buffer[c_idx + 2] = float_to_u8(out[2]);
            self.color_buffer[c_idx + 3] = float_to_u8(out[3]);
        }
    }

    /// Reads a rectangle of RGBA8 pixels from the currently bound framebuffer.
    /// Returns [`WebGlError::SecurityError`] if the context is origin-tainted.
    pub fn read_pixels(
        &mut self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        pixel_type: u32,
    ) -> Result<Vec<u8>, WebGlError> {
        if !self.origin_clean {
            return Err(WebGlError::SecurityError);
        }
        if width < 0 || height < 0 {
            self.push_error(INVALID_VALUE);
            return Ok(Vec::new());
        }
        if format != RGBA || pixel_type != UNSIGNED_BYTE {
            self.push_error(INVALID_ENUM);
            return Ok(Vec::new());
        }
        let w = width as usize;
        let h = height as usize;
        let byte_len = w
            .checked_mul(h)
            .and_then(|n| n.checked_mul(4))
            .ok_or(WebGlError::OutOfMemory)?;
        if byte_len > self.limits.max_framebuffer_bytes {
            self.push_error(OUT_OF_MEMORY);
            return Err(WebGlError::LimitExceeded("readPixels byte size"));
        }
        if self.context_lost {
            return Ok(vec![0u8; byte_len]);
        }
        let Some((fb_w, fb_h)) = self.active_target_dims() else {
            self.push_error(INVALID_FRAMEBUFFER_OPERATION);
            return Ok(vec![0u8; byte_len]);
        };

        let src_buf: &[u8] = if let Some(fbo_id) = self.bound_framebuffer {
            let tid = self
                .framebuffers
                .get(&fbo_id)
                .and_then(|f| f.color_attachment);
            match tid.and_then(|t| self.textures.get(&t)) {
                Some(tex) => &tex.pixels,
                None => return Ok(vec![0u8; byte_len]),
            }
        } else {
            &self.color_buffer
        };

        let mut out = vec![0u8; byte_len];
        for row in 0..h {
            let sy = y.saturating_add(row as i32);
            if sy < 0 || sy >= fb_h as i32 {
                continue;
            }
            for col in 0..w {
                let sx = x.saturating_add(col as i32);
                if sx < 0 || sx >= fb_w as i32 {
                    continue;
                }
                let src_idx = ((sy as usize) * (fb_w as usize) + (sx as usize)) * 4;
                let dst_idx = (row * w + col) * 4;
                if src_idx + 4 <= src_buf.len() {
                    out[dst_idx..dst_idx + 4].copy_from_slice(&src_buf[src_idx..src_idx + 4]);
                }
            }
        }
        Ok(out)
    }
}

// ---- Math & Rasterization Helpers ------------------------------------------

fn checked_fb_sizes(
    width: u32,
    height: u32,
    limits: &WebGlLimits,
) -> Result<(usize, usize), WebGlError> {
    if width > limits.max_width || height > limits.max_height {
        return Err(WebGlError::InvalidDimensions { width, height });
    }
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or(WebGlError::OutOfMemory)?;
    let color_bytes = pixels.checked_mul(4).ok_or(WebGlError::OutOfMemory)?;
    let total_bytes = pixels.checked_mul(8).ok_or(WebGlError::OutOfMemory)?;
    if total_bytes > limits.max_framebuffer_bytes {
        return Err(WebGlError::LimitExceeded("framebuffer bytes"));
    }
    Ok((color_bytes, pixels))
}

fn is_valid_blend_factor(f: u32) -> bool {
    matches!(
        f,
        ZERO | ONE
            | SRC_COLOR
            | ONE_MINUS_SRC_COLOR
            | SRC_ALPHA
            | ONE_MINUS_SRC_ALPHA
            | DST_ALPHA
            | ONE_MINUS_DST_ALPHA
            | DST_COLOR
            | ONE_MINUS_DST_COLOR
    )
}

fn is_valid_draw_mode(mode: u32) -> bool {
    matches!(
        mode,
        POINTS | LINES | LINE_LOOP | LINE_STRIP | TRIANGLES | TRIANGLE_STRIP | TRIANGLE_FAN
    )
}

fn float_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn clamp_rect(r: [i32; 4], w: u32, h: u32) -> (u32, u32, u32, u32) {
    let x0 = r[0].clamp(0, w as i32) as u32;
    let y0 = r[1].clamp(0, h as i32) as u32;
    let x1 = r[0].saturating_add(r[2]).clamp(0, w as i32) as u32;
    let y1 = r[1].saturating_add(r[3]).clamp(0, h as i32) as u32;
    (x0, x1.max(x0), y0, y1.max(y0))
}

fn intersect_rects(a: (u32, u32, u32, u32), b: (u32, u32, u32, u32)) -> (u32, u32, u32, u32) {
    let x0 = a.0.max(b.0);
    let x1 = a.1.min(b.1).max(x0);
    let y0 = a.2.max(b.2);
    let y1 = a.3.min(b.3).max(y0);
    (x0, x1, y0, y1)
}

fn edge_fn(a: [f32; 3], b: [f32; 3], px: f32, py: f32) -> f32 {
    (px - a[0]) * (b[1] - a[1]) - (py - a[1]) * (b[0] - a[0])
}

fn lerp_vec4(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        a[3] + (b[3] - a[3]) * t,
    ]
}

fn mul_mat4_vec4(m: &[f32; 16], v: [f32; 4]) -> [f32; 4] {
    [
        m[0] * v[0] + m[4] * v[1] + m[8] * v[2] + m[12] * v[3],
        m[1] * v[0] + m[5] * v[1] + m[9] * v[2] + m[13] * v[3],
        m[2] * v[0] + m[6] * v[1] + m[10] * v[2] + m[14] * v[3],
        m[3] * v[0] + m[7] * v[1] + m[11] * v[2] + m[15] * v[3],
    ]
}

fn passes_depth_test(incoming: f32, stored: f32, func: u32) -> bool {
    match func {
        NEVER => false,
        LESS => incoming < stored,
        EQUAL => (incoming - stored).abs() <= 1e-6,
        LEQUAL => incoming <= stored,
        GREATER => incoming > stored,
        NOTEQUAL => (incoming - stored).abs() > 1e-6,
        GEQUAL => incoming >= stored,
        ALWAYS => true,
        _ => true,
    }
}

fn blend_factor_vec(factor: u32, src: [f32; 4], dst: [f32; 4]) -> [f32; 4] {
    match factor {
        ZERO => [0.0, 0.0, 0.0, 0.0],
        ONE => [1.0, 1.0, 1.0, 1.0],
        SRC_COLOR => src,
        ONE_MINUS_SRC_COLOR => [1.0 - src[0], 1.0 - src[1], 1.0 - src[2], 1.0 - src[3]],
        SRC_ALPHA => [src[3]; 4],
        ONE_MINUS_SRC_ALPHA => [1.0 - src[3]; 4],
        DST_ALPHA => [dst[3]; 4],
        ONE_MINUS_DST_ALPHA => [1.0 - dst[3]; 4],
        DST_COLOR => dst,
        ONE_MINUS_DST_COLOR => [1.0 - dst[0], 1.0 - dst[1], 1.0 - dst[2], 1.0 - dst[3]],
        _ => [1.0, 1.0, 1.0, 1.0],
    }
}

fn blend_rgba(src: [f32; 4], dst: [f32; 4], sfactor: u32, dfactor: u32) -> [f32; 4] {
    let sf = blend_factor_vec(sfactor, src, dst);
    let df = blend_factor_vec(dfactor, src, dst);
    [
        (src[0] * sf[0] + dst[0] * df[0]).clamp(0.0, 1.0),
        (src[1] * sf[1] + dst[1] * df[1]).clamp(0.0, 1.0),
        (src[2] * sf[2] + dst[2] * df[2]).clamp(0.0, 1.0),
        (src[3] * sf[3] + dst[3] * df[3]).clamp(0.0, 1.0),
    ]
}

fn find_attrib_slot(prog: &ProgramObject, names: &[&str]) -> Option<u32> {
    for &n in names {
        if let Some(&loc) = prog.attributes.get(n) {
            return Some(loc);
        }
    }
    None
}

fn read_attrib_vec4(
    attrib: &VertexAttribState,
    buffers: &HashMap<BufferId, BufferObject>,
    vertex_index: u32,
) -> [f32; 4] {
    let mut out = [0.0f32, 0.0, 0.0, 1.0];
    if !attrib.enabled {
        return out;
    }
    let Some(buf_id) = attrib.buffer else {
        return out;
    };
    let Some(buf) = buffers.get(&buf_id) else {
        return out;
    };
    let comp_size = match attrib.data_type {
        BYTE | UNSIGNED_BYTE => 1usize,
        SHORT | UNSIGNED_SHORT => 2usize,
        FLOAT => 4usize,
        _ => return out,
    };
    let stride = if attrib.stride == 0 {
        (attrib.size as usize) * comp_size
    } else {
        attrib.stride
    };
    let Some(base) = attrib
        .offset
        .checked_add((vertex_index as usize).saturating_mul(stride))
    else {
        return out;
    };
    for (c, slot) in out
        .iter_mut()
        .enumerate()
        .take((attrib.size as usize).min(4))
    {
        let Some(off) = base.checked_add(c * comp_size) else {
            break;
        };
        if off + comp_size > buf.data.len() {
            break;
        }
        *slot = match attrib.data_type {
            FLOAT => f32::from_le_bytes([
                buf.data[off],
                buf.data[off + 1],
                buf.data[off + 2],
                buf.data[off + 3],
            ]),
            UNSIGNED_BYTE => {
                let v = f32::from(buf.data[off]);
                if attrib.normalized { v / 255.0 } else { v }
            }
            BYTE => {
                let v = f32::from(buf.data[off] as i8);
                if attrib.normalized {
                    (v / 127.0).max(-1.0)
                } else {
                    v
                }
            }
            UNSIGNED_SHORT => {
                let v = f32::from(u16::from_le_bytes([buf.data[off], buf.data[off + 1]]));
                if attrib.normalized { v / 65535.0 } else { v }
            }
            SHORT => {
                let v = f32::from(i16::from_le_bytes([buf.data[off], buf.data[off + 1]]));
                if attrib.normalized {
                    (v / 32767.0).max(-1.0)
                } else {
                    v
                }
            }
            _ => 0.0,
        };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const VS_100: &str = r#"
        attribute vec2 a_position;
        void main() {
            gl_Position = vec4(a_position, 0.0, 1.0);
        }
    "#;

    const FS_100_RED: &str = r#"
        precision mediump float;
        void main() {
            gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0);
        }
    "#;

    const VS_300: &str = r#"#version 300 es
        layout(location = 0) in vec3 a_position;
        uniform mat4 u_mvp;
        void main() {
            gl_Position = u_mvp * vec4(a_position, 1.0);
        }
    "#;

    const FS_300_UNIFORM: &str = r#"#version 300 es
        precision highp float;
        uniform vec4 u_color;
        out vec4 fragColor;
        void main() {
            fragColor = u_color;
        }
    "#;

    fn floats_to_bytes(floats: &[f32]) -> Vec<u8> {
        let mut out = Vec::with_capacity(floats.len() * 4);
        for &f in floats {
            out.extend_from_slice(&f.to_le_bytes());
        }
        out
    }

    fn build_program(ctx: &mut WebGlContext, vs_src: &str, fs_src: &str) -> ProgramId {
        let vs = ctx.create_shader(VERTEX_SHADER).unwrap();
        ctx.shader_source(vs, vs_src);
        ctx.compile_shader(vs);
        assert_eq!(ctx.get_shader_parameter(vs, COMPILE_STATUS), Some(true));

        let fs = ctx.create_shader(FRAGMENT_SHADER).unwrap();
        ctx.shader_source(fs, fs_src);
        ctx.compile_shader(fs);
        assert_eq!(ctx.get_shader_parameter(fs, COMPILE_STATUS), Some(true));

        let prog = ctx.create_program().unwrap();
        ctx.attach_shader(prog, vs);
        ctx.attach_shader(prog, fs);
        ctx.link_program(prog);
        assert_eq!(ctx.get_program_parameter(prog, LINK_STATUS), Some(true));
        prog
    }

    #[test]
    fn glsl_100_and_300_validation_and_wgsl_translation() {
        let limits = WebGlLimits::default();

        let vt1 =
            validate_and_translate_glsl(VS_100, ShaderStage::Vertex, WebGlVersion::WebGl1, &limits)
                .expect("valid GLSL 100 vertex shader");
        assert_eq!(vt1.glsl_version, 100);
        assert!(
            vt1.wgsl
                .contains("@vertex fn main(in: VertexInput) -> VertexOutput")
        );
        assert!(vt1.wgsl.contains("@location(0) a_position: vec2<f32>"));
        assert!(
            vt1.wgsl
                .contains("out.position = vec4<f32>(in.a_position, 0.0, 1.0);")
        );

        let ft1 = validate_and_translate_glsl(
            FS_100_RED,
            ShaderStage::Fragment,
            WebGlVersion::WebGl1,
            &limits,
        )
        .expect("valid GLSL 100 fragment shader");
        assert!(
            ft1.wgsl
                .contains("@fragment fn main() -> @location(0) vec4<f32>")
        );
        assert_eq!(ft1.constant_frag_color, Some([1.0, 0.0, 0.0, 1.0]));

        // GLSL 300 es rejected on WebGL 1, accepted on WebGL 2.
        assert!(
            validate_and_translate_glsl(VS_300, ShaderStage::Vertex, WebGlVersion::WebGl1, &limits)
                .is_err()
        );
        let vt2 =
            validate_and_translate_glsl(VS_300, ShaderStage::Vertex, WebGlVersion::WebGl2, &limits)
                .expect("valid GLSL 300 vertex shader");
        assert_eq!(vt2.glsl_version, 300);
        assert!(
            vt2.wgsl
                .contains("@group(0) @binding(0) var<uniform> u_mvp: mat4x4<f32>;")
        );

        let ft2 = validate_and_translate_glsl(
            FS_300_UNIFORM,
            ShaderStage::Fragment,
            WebGlVersion::WebGl2,
            &limits,
        )
        .expect("valid GLSL 300 fragment shader");
        assert!(
            ft2.wgsl
                .contains("@group(0) @binding(0) var<uniform> u_color: vec4<f32>;")
        );
        assert!(ft2.uses_uniform_color);

        // Negative validation cases.
        assert!(
            validate_and_translate_glsl(
                "void main() { }",
                ShaderStage::Vertex,
                WebGlVersion::WebGl1,
                &limits
            )
            .is_err()
        );
        assert!(
            validate_and_translate_glsl(
                "void main() { gl_Position = vec4(0.0); goto end; }",
                ShaderStage::Vertex,
                WebGlVersion::WebGl1,
                &limits
            )
            .is_err()
        );
        assert!(
            validate_and_translate_glsl(
                "#version 300 es\nvoid main() { gl_FragColor = vec4(1.0); }",
                ShaderStage::Fragment,
                WebGlVersion::WebGl2,
                &limits
            )
            .is_err()
        );
    }

    #[test]
    fn draw_arrays_triangle_and_read_pixels() {
        let mut ctx =
            WebGlContext::new(WebGlVersion::WebGl1, 16, 16, WebGlLimits::default()).unwrap();
        let prog = build_program(&mut ctx, VS_100, FS_100_RED);
        ctx.use_program(Some(prog));

        // Fullscreen covering triangle in clip space.
        let verts = floats_to_bytes(&[-1.0, -1.0, 3.0, -1.0, -1.0, 3.0]);
        let vbo = ctx.create_buffer().unwrap();
        ctx.bind_buffer(ARRAY_BUFFER, Some(vbo));
        ctx.buffer_data(ARRAY_BUFFER, &verts, STATIC_DRAW);

        let loc = ctx.get_attrib_location(prog, "a_position");
        assert_eq!(loc, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.vertex_attrib_pointer(0, 2, FLOAT, false, 0, 0);

        ctx.clear_color(0.0, 0.0, 1.0, 1.0);
        ctx.clear(COLOR_BUFFER_BIT);
        ctx.draw_arrays(TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), NO_ERROR);

        let px = ctx.read_pixels(8, 8, 1, 1, RGBA, UNSIGNED_BYTE).unwrap();
        assert_eq!(px, vec![255, 0, 0, 255]);
    }

    #[test]
    fn depth_test_and_blending() {
        let mut ctx =
            WebGlContext::new(WebGlVersion::WebGl2, 8, 8, WebGlLimits::default()).unwrap();
        let prog = build_program(&mut ctx, VS_300, FS_300_UNIFORM);
        ctx.use_program(Some(prog));
        let u_mvp = ctx.get_uniform_location(prog, "u_mvp").unwrap();
        let u_color = ctx.get_uniform_location(prog, "u_color").unwrap();
        let identity = [
            1.0, 0.0, 0.0, 0.0, //
            0.0, 1.0, 0.0, 0.0, //
            0.0, 0.0, 1.0, 0.0, //
            0.0, 0.0, 0.0, 1.0,
        ];
        ctx.uniform_matrix4fv(&u_mvp, false, &identity);

        let vao = ctx.create_vertex_array().unwrap();
        ctx.bind_vertex_array(Some(vao));
        let vbo = ctx.create_buffer().unwrap();
        ctx.bind_buffer(ARRAY_BUFFER, Some(vbo));

        // Near triangle at z = -0.5 (green), then far triangle at z = 0.5 (red).
        let near_far = floats_to_bytes(&[
            -1.0, -1.0, -0.5, 3.0, -1.0, -0.5, -1.0, 3.0, -0.5, // near
            -1.0, -1.0, 0.5, 3.0, -1.0, 0.5, -1.0, 3.0, 0.5, // far
        ]);
        ctx.buffer_data(ARRAY_BUFFER, &near_far, STATIC_DRAW);
        ctx.enable_vertex_attrib_array(0);
        ctx.vertex_attrib_pointer(0, 3, FLOAT, false, 0, 0);

        ctx.enable(DEPTH_TEST);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear_depth(1.0);
        ctx.clear(COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT);

        ctx.uniform4f(&u_color, 0.0, 1.0, 0.0, 1.0);
        ctx.draw_arrays(TRIANGLES, 0, 3);
        ctx.uniform4f(&u_color, 1.0, 0.0, 0.0, 1.0);
        ctx.draw_arrays(TRIANGLES, 3, 3);

        // Far red triangle must be rejected by depth test -> green survives.
        let px = ctx.read_pixels(4, 4, 1, 1, RGBA, UNSIGNED_BYTE).unwrap();
        assert_eq!(px, vec![0, 255, 0, 255]);

        // Now test alpha blending on top (disable depth test).
        ctx.disable(DEPTH_TEST);
        ctx.enable(BLEND);
        ctx.blend_func(SRC_ALPHA, ONE_MINUS_SRC_ALPHA);
        ctx.uniform4f(&u_color, 1.0, 0.0, 0.0, 0.5);
        ctx.draw_arrays(TRIANGLES, 0, 3);
        let blended = ctx.read_pixels(4, 4, 1, 1, RGBA, UNSIGNED_BYTE).unwrap();
        assert!((i32::from(blended[0]) - 128).abs() <= 1);
        assert!((i32::from(blended[1]) - 128).abs() <= 1);
    }

    #[test]
    fn fbo_offscreen_rendering() {
        let mut ctx =
            WebGlContext::new(WebGlVersion::WebGl1, 8, 8, WebGlLimits::default()).unwrap();
        let tex = ctx.create_texture().unwrap();
        ctx.bind_texture(TEXTURE_2D, Some(tex));
        ctx.tex_image_2d(TEXTURE_2D, 0, RGBA, 4, 4, 0, RGBA, UNSIGNED_BYTE, None);
        ctx.tex_parameteri(TEXTURE_2D, TEXTURE_MIN_FILTER, NEAREST as i32);

        let fbo = ctx.create_framebuffer().unwrap();
        ctx.bind_framebuffer(FRAMEBUFFER, Some(fbo));
        ctx.framebuffer_texture_2d(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, Some(tex), 0);
        assert_eq!(
            ctx.check_framebuffer_status(FRAMEBUFFER),
            FRAMEBUFFER_COMPLETE
        );

        ctx.viewport(0, 0, 4, 4);
        ctx.clear_color(0.0, 0.5, 1.0, 1.0);
        ctx.clear(COLOR_BUFFER_BIT);

        let fbo_px = ctx.read_pixels(2, 2, 1, 1, RGBA, UNSIGNED_BYTE).unwrap();
        assert_eq!(fbo_px, vec![0, 128, 255, 255]);

        // Default framebuffer remains untouched (transparent black).
        ctx.bind_framebuffer(FRAMEBUFFER, None);
        let def_px = ctx.read_pixels(2, 2, 1, 1, RGBA, UNSIGNED_BYTE).unwrap();
        assert_eq!(def_px, vec![0, 0, 0, 0]);
    }

    #[test]
    fn context_loss_tainting_and_limits() {
        let limits = WebGlLimits {
            max_buffers: 1,
            max_buffer_bytes: 16,
            max_shader_nesting_depth: 3,
            ..WebGlLimits::default()
        };
        let mut ctx = WebGlContext::new(WebGlVersion::WebGl1, 4, 4, limits).unwrap();

        // Buffer count & byte budget enforcement (atomic preservation).
        let b1 = ctx.create_buffer().unwrap();
        assert!(ctx.create_buffer().is_none());
        assert_eq!(ctx.get_error(), OUT_OF_MEMORY);

        ctx.bind_buffer(ARRAY_BUFFER, Some(b1));
        ctx.buffer_data(ARRAY_BUFFER, &[1u8; 8], STATIC_DRAW);
        assert_eq!(ctx.get_error(), NO_ERROR);
        ctx.buffer_data(ARRAY_BUFFER, &[2u8; 32], STATIC_DRAW);
        assert_eq!(ctx.get_error(), OUT_OF_MEMORY);
        // Old 8-byte buffer preserved; sub_data at offset 4 len 4 succeeds.
        ctx.buffer_sub_data(ARRAY_BUFFER, 4, &[3u8; 4]);
        assert_eq!(ctx.get_error(), NO_ERROR);

        // Nesting depth enforcement.
        let deep = "void main() { {{{{ gl_Position = vec4(0.0); }}}} }";
        assert!(
            validate_and_translate_glsl(deep, ShaderStage::Vertex, WebGlVersion::WebGl1, &limits)
                .is_err()
        );

        // Context loss & restore.
        ctx.lose_context();
        assert!(ctx.is_context_lost());
        assert_eq!(ctx.get_error(), CONTEXT_LOST_WEBGL);
        assert!(ctx.create_shader(VERTEX_SHADER).is_none());
        ctx.restore_context();
        assert!(!ctx.is_context_lost());
        assert!(ctx.create_shader(VERTEX_SHADER).is_some());

        // Tainting rejects readPixels with SecurityError.
        assert!(ctx.is_origin_clean());
        ctx.mark_tainted();
        assert!(!ctx.is_origin_clean());
        assert_eq!(
            ctx.read_pixels(0, 0, 1, 1, RGBA, UNSIGNED_BYTE),
            Err(WebGlError::SecurityError)
        );
    }
}
