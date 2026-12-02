//! WebGL 1.0 and WebGL 2.0 JavaScript bindings (`WebGLRenderingContext`,
//! `WebGL2RenderingContext`, and opaque WebGL resource handle interfaces)
//! backed by `rustic_raster::webgl::WebGlContext`.

use std::cell::RefCell;
use std::rc::Rc;

use rustic_js::runtime::{
    Abrupt, Agent, JsResult, ObjectId, PropertyDescriptor, PropertyKey, Value,
};
use rustic_raster::webgl::{
    self, BufferId, FramebufferId, ParameterValue, ProgramId, ShaderId, TextureId, UniformLocation,
    VertexArrayId, WebGlContext, WebGlError, WebGlLimits, WebGlVersion,
};

use super::events::define_method;
use super::{illegal_constructor, install_interface, prototype, required_arg};
use crate::dom_exception;
use crate::webidl::{IntegerConversion, coerce_string, to_long, to_unsigned_long};

pub(super) const WEBGL_CONTEXT: &str = "WebGLRenderingContext";
pub(super) const WEBGL2_CONTEXT: &str = "WebGL2RenderingContext";
const WEBGL_SHADER: &str = "WebGLShader";
const WEBGL_PROGRAM: &str = "WebGLProgram";
const WEBGL_BUFFER: &str = "WebGLBuffer";
const WEBGL_TEXTURE: &str = "WebGLTexture";
const WEBGL_FRAMEBUFFER: &str = "WebGLFramebuffer";
const WEBGL_VAO: &str = "WebGLVertexArrayObject";
const WEBGL_UNIFORM_LOCATION: &str = "WebGLUniformLocation";

const GL_CONSTANTS: &[(&str, u32)] = &[
    // Errors
    ("NO_ERROR", webgl::NO_ERROR),
    ("INVALID_ENUM", webgl::INVALID_ENUM),
    ("INVALID_VALUE", webgl::INVALID_VALUE),
    ("INVALID_OPERATION", webgl::INVALID_OPERATION),
    ("OUT_OF_MEMORY", webgl::OUT_OF_MEMORY),
    (
        "INVALID_FRAMEBUFFER_OPERATION",
        webgl::INVALID_FRAMEBUFFER_OPERATION,
    ),
    ("CONTEXT_LOST_WEBGL", webgl::CONTEXT_LOST_WEBGL),
    // Clear bits
    ("DEPTH_BUFFER_BIT", webgl::DEPTH_BUFFER_BIT),
    ("STENCIL_BUFFER_BIT", webgl::STENCIL_BUFFER_BIT),
    ("COLOR_BUFFER_BIT", webgl::COLOR_BUFFER_BIT),
    // Primitives
    ("POINTS", webgl::POINTS),
    ("LINES", webgl::LINES),
    ("LINE_LOOP", webgl::LINE_LOOP),
    ("LINE_STRIP", webgl::LINE_STRIP),
    ("TRIANGLES", webgl::TRIANGLES),
    ("TRIANGLE_STRIP", webgl::TRIANGLE_STRIP),
    ("TRIANGLE_FAN", webgl::TRIANGLE_FAN),
    // Blending
    ("ZERO", webgl::ZERO),
    ("ONE", webgl::ONE),
    ("SRC_COLOR", webgl::SRC_COLOR),
    ("ONE_MINUS_SRC_COLOR", webgl::ONE_MINUS_SRC_COLOR),
    ("SRC_ALPHA", webgl::SRC_ALPHA),
    ("ONE_MINUS_SRC_ALPHA", webgl::ONE_MINUS_SRC_ALPHA),
    ("DST_ALPHA", webgl::DST_ALPHA),
    ("ONE_MINUS_DST_ALPHA", webgl::ONE_MINUS_DST_ALPHA),
    ("DST_COLOR", webgl::DST_COLOR),
    ("ONE_MINUS_DST_COLOR", webgl::ONE_MINUS_DST_COLOR),
    // Depth & culling
    ("NEVER", webgl::NEVER),
    ("LESS", webgl::LESS),
    ("EQUAL", webgl::EQUAL),
    ("LEQUAL", webgl::LEQUAL),
    ("GREATER", webgl::GREATER),
    ("NOTEQUAL", webgl::NOTEQUAL),
    ("GEQUAL", webgl::GEQUAL),
    ("ALWAYS", webgl::ALWAYS),
    ("FRONT", webgl::FRONT),
    ("BACK", webgl::BACK),
    ("FRONT_AND_BACK", webgl::FRONT_AND_BACK),
    ("CW", webgl::CW),
    ("CCW", webgl::CCW),
    // Capabilities
    ("CULL_FACE", webgl::CULL_FACE),
    ("DEPTH_TEST", webgl::DEPTH_TEST),
    ("BLEND", webgl::BLEND),
    ("SCISSOR_TEST", webgl::SCISSOR_TEST),
    // Buffers
    ("ARRAY_BUFFER", webgl::ARRAY_BUFFER),
    ("ELEMENT_ARRAY_BUFFER", webgl::ELEMENT_ARRAY_BUFFER),
    ("STREAM_DRAW", webgl::STREAM_DRAW),
    ("STATIC_DRAW", webgl::STATIC_DRAW),
    ("DYNAMIC_DRAW", webgl::DYNAMIC_DRAW),
    // Data types
    ("BYTE", webgl::BYTE),
    ("UNSIGNED_BYTE", webgl::UNSIGNED_BYTE),
    ("SHORT", webgl::SHORT),
    ("UNSIGNED_SHORT", webgl::UNSIGNED_SHORT),
    ("INT", webgl::INT),
    ("UNSIGNED_INT", webgl::UNSIGNED_INT),
    ("FLOAT", webgl::FLOAT),
    // Pixel formats
    ("ALPHA", webgl::ALPHA),
    ("RGB", webgl::RGB),
    ("RGBA", webgl::RGBA),
    ("LUMINANCE", webgl::LUMINANCE),
    ("LUMINANCE_ALPHA", webgl::LUMINANCE_ALPHA),
    // Shaders & programs
    ("FRAGMENT_SHADER", webgl::FRAGMENT_SHADER),
    ("VERTEX_SHADER", webgl::VERTEX_SHADER),
    ("DELETE_STATUS", webgl::DELETE_STATUS),
    ("COMPILE_STATUS", webgl::COMPILE_STATUS),
    ("LINK_STATUS", webgl::LINK_STATUS),
    ("VALIDATE_STATUS", webgl::VALIDATE_STATUS),
    ("ATTACHED_SHADERS", webgl::ATTACHED_SHADERS),
    ("ACTIVE_UNIFORMS", webgl::ACTIVE_UNIFORMS),
    ("ACTIVE_ATTRIBUTES", webgl::ACTIVE_ATTRIBUTES),
    // Textures
    ("TEXTURE_2D", webgl::TEXTURE_2D),
    ("TEXTURE0", webgl::TEXTURE0),
    ("TEXTURE_MAG_FILTER", webgl::TEXTURE_MAG_FILTER),
    ("TEXTURE_MIN_FILTER", webgl::TEXTURE_MIN_FILTER),
    ("TEXTURE_WRAP_S", webgl::TEXTURE_WRAP_S),
    ("TEXTURE_WRAP_T", webgl::TEXTURE_WRAP_T),
    ("NEAREST", webgl::NEAREST),
    ("LINEAR", webgl::LINEAR),
    ("REPEAT", webgl::REPEAT),
    ("CLAMP_TO_EDGE", webgl::CLAMP_TO_EDGE),
    ("MIRRORED_REPEAT", webgl::MIRRORED_REPEAT),
    // Framebuffers
    ("FRAMEBUFFER", webgl::FRAMEBUFFER),
    ("COLOR_ATTACHMENT0", webgl::COLOR_ATTACHMENT0),
    ("DEPTH_ATTACHMENT", webgl::DEPTH_ATTACHMENT),
    ("FRAMEBUFFER_COMPLETE", webgl::FRAMEBUFFER_COMPLETE),
    (
        "FRAMEBUFFER_INCOMPLETE_ATTACHMENT",
        webgl::FRAMEBUFFER_INCOMPLETE_ATTACHMENT,
    ),
    (
        "FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT",
        webgl::FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT,
    ),
    ("FRAMEBUFFER_UNSUPPORTED", webgl::FRAMEBUFFER_UNSUPPORTED),
    // Parameters
    ("VENDOR", webgl::VENDOR),
    ("RENDERER", webgl::RENDERER),
    ("VERSION", webgl::VERSION),
    ("SHADING_LANGUAGE_VERSION", webgl::SHADING_LANGUAGE_VERSION),
    ("MAX_TEXTURE_SIZE", webgl::MAX_TEXTURE_SIZE),
    ("MAX_VERTEX_ATTRIBS", webgl::MAX_VERTEX_ATTRIBS),
    ("MAX_VIEWPORT_DIMS", webgl::MAX_VIEWPORT_DIMS),
    ("VIEWPORT", webgl::VIEWPORT),
    ("SCISSOR_BOX", webgl::SCISSOR_BOX),
    ("COLOR_CLEAR_VALUE", webgl::COLOR_CLEAR_VALUE),
    ("DEPTH_CLEAR_VALUE", webgl::DEPTH_CLEAR_VALUE),
    ("ACTIVE_TEXTURE", webgl::ACTIVE_TEXTURE),
    ("CURRENT_PROGRAM", webgl::CURRENT_PROGRAM),
    ("ARRAY_BUFFER_BINDING", webgl::ARRAY_BUFFER_BINDING),
    (
        "ELEMENT_ARRAY_BUFFER_BINDING",
        webgl::ELEMENT_ARRAY_BUFFER_BINDING,
    ),
    ("FRAMEBUFFER_BINDING", webgl::FRAMEBUFFER_BINDING),
    ("VERTEX_ARRAY_BINDING", webgl::VERTEX_ARRAY_BINDING),
];

// ---- Host State Types ------------------------------------------------------

struct WebGlContextState {
    canvas_obj: Value,
    ctx: Rc<RefCell<WebGlContext>>,
}

fn trace_webgl_context(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    if let Some(st) = state.downcast_ref::<WebGlContextState>() {
        visit(st.canvas_obj);
    }
}

struct ShaderHandle(ShaderId);
struct ProgramHandle(ProgramId);
struct BufferHandle(BufferId);
struct TextureHandle(TextureId);
struct FramebufferHandle(FramebufferId);
struct VaoHandle(VertexArrayId);
struct UniformLocationHandle(UniformLocation);

// ---- Construction & Installation -------------------------------------------

pub(super) fn new_context(
    agent: &mut Agent,
    version: WebGlVersion,
    canvas_obj: Value,
    width: u32,
    height: u32,
) -> JsResult<(Value, Rc<RefCell<WebGlContext>>)> {
    let ctx = WebGlContext::new(version, width, height, WebGlLimits::default())
        .map_err(|e| webgl_error_to_abrupt(agent, e))?;
    let ctx_rc = Rc::new(RefCell::new(ctx));
    let interface = match version {
        WebGlVersion::WebGl1 => WEBGL_CONTEXT,
        WebGlVersion::WebGl2 => WEBGL2_CONTEXT,
    };
    let proto = prototype(agent, interface)?;
    let obj = agent.new_traced_host_state(
        WEBGL_CONTEXT,
        proto,
        WebGlContextState {
            canvas_obj,
            ctx: Rc::clone(&ctx_rc),
        },
        0,
        Some(trace_webgl_context),
    )?;
    Ok((Value::object(obj), ctx_rc))
}

fn define_constants(agent: &mut Agent, target: ObjectId) -> JsResult<()> {
    for &(name, val) in GL_CONSTANTS {
        let key = agent.heap.key(name)?;
        agent.define_property_or_throw(
            target,
            key,
            PropertyDescriptor::data_with(Value::number(f64::from(val)), false, true, false),
        )?;
    }
    Ok(())
}

fn define_ctor_constants(agent: &mut Agent, interface: &str) -> JsResult<()> {
    let key = agent.heap.key(interface)?;
    let ctor_val = agent.get(agent.intrinsics.global, key)?;
    if let Some(ctor_obj) = ctor_val.as_object() {
        define_constants(agent, ctor_obj)?;
    }
    Ok(())
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    // Opaque handle interfaces
    for iface in [
        WEBGL_SHADER,
        WEBGL_PROGRAM,
        WEBGL_BUFFER,
        WEBGL_TEXTURE,
        WEBGL_FRAMEBUFFER,
        WEBGL_VAO,
        WEBGL_UNIFORM_LOCATION,
    ] {
        install_interface(agent, iface, None, illegal_constructor, 0, &[], |_, _| {
            Ok(())
        })?;
    }

    // WebGLRenderingContext (WebGL 1.0)
    install_interface(
        agent,
        WEBGL_CONTEXT,
        None,
        illegal_constructor,
        0,
        &[
            ("canvas", "get canvas", gl_get_canvas),
            (
                "drawingBufferWidth",
                "get drawingBufferWidth",
                gl_get_drawing_buffer_width,
            ),
            (
                "drawingBufferHeight",
                "get drawingBufferHeight",
                gl_get_drawing_buffer_height,
            ),
        ],
        |agent, proto| {
            define_constants(agent, proto)?;
            define_method(agent, proto, "getError", gl_get_error, 0)?;
            define_method(agent, proto, "isContextLost", gl_is_context_lost, 0)?;
            define_method(agent, proto, "getParameter", gl_get_parameter, 1)?;
            define_method(agent, proto, "viewport", gl_viewport, 4)?;
            define_method(agent, proto, "scissor", gl_scissor, 4)?;
            define_method(agent, proto, "clearColor", gl_clear_color, 4)?;
            define_method(agent, proto, "clearDepth", gl_clear_depth, 1)?;
            define_method(agent, proto, "clear", gl_clear, 1)?;
            define_method(agent, proto, "enable", gl_enable, 1)?;
            define_method(agent, proto, "disable", gl_disable, 1)?;
            define_method(agent, proto, "blendFunc", gl_blend_func, 2)?;
            define_method(agent, proto, "depthFunc", gl_depth_func, 1)?;
            define_method(agent, proto, "cullFace", gl_cull_face, 1)?;
            define_method(agent, proto, "frontFace", gl_front_face, 1)?;

            define_method(agent, proto, "createShader", gl_create_shader, 1)?;
            define_method(agent, proto, "shaderSource", gl_shader_source, 2)?;
            define_method(agent, proto, "compileShader", gl_compile_shader, 1)?;
            define_method(
                agent,
                proto,
                "getShaderParameter",
                gl_get_shader_parameter,
                2,
            )?;
            define_method(agent, proto, "getShaderInfoLog", gl_get_shader_info_log, 1)?;
            define_method(agent, proto, "deleteShader", gl_delete_shader, 1)?;

            define_method(agent, proto, "createProgram", gl_create_program, 0)?;
            define_method(agent, proto, "attachShader", gl_attach_shader, 2)?;
            define_method(agent, proto, "linkProgram", gl_link_program, 1)?;
            define_method(agent, proto, "useProgram", gl_use_program, 1)?;
            define_method(
                agent,
                proto,
                "getProgramParameter",
                gl_get_program_parameter,
                2,
            )?;
            define_method(
                agent,
                proto,
                "getProgramInfoLog",
                gl_get_program_info_log,
                1,
            )?;
            define_method(agent, proto, "deleteProgram", gl_delete_program, 1)?;

            define_method(agent, proto, "getAttribLocation", gl_get_attrib_location, 2)?;
            define_method(
                agent,
                proto,
                "getUniformLocation",
                gl_get_uniform_location,
                2,
            )?;
            define_method(agent, proto, "uniform1f", gl_uniform1f, 2)?;
            define_method(agent, proto, "uniform2f", gl_uniform2f, 3)?;
            define_method(agent, proto, "uniform3f", gl_uniform3f, 4)?;
            define_method(agent, proto, "uniform4f", gl_uniform4f, 5)?;
            define_method(agent, proto, "uniform1i", gl_uniform1i, 2)?;
            define_method(agent, proto, "uniformMatrix4fv", gl_uniform_matrix4fv, 3)?;

            define_method(agent, proto, "createBuffer", gl_create_buffer, 0)?;
            define_method(agent, proto, "bindBuffer", gl_bind_buffer, 2)?;
            define_method(agent, proto, "bufferData", gl_buffer_data, 3)?;
            define_method(agent, proto, "bufferSubData", gl_buffer_sub_data, 3)?;
            define_method(agent, proto, "deleteBuffer", gl_delete_buffer, 1)?;

            define_method(
                agent,
                proto,
                "enableVertexAttribArray",
                gl_enable_vertex_attrib_array,
                1,
            )?;
            define_method(
                agent,
                proto,
                "disableVertexAttribArray",
                gl_disable_vertex_attrib_array,
                1,
            )?;
            define_method(
                agent,
                proto,
                "vertexAttribPointer",
                gl_vertex_attrib_pointer,
                6,
            )?;

            define_method(agent, proto, "drawArrays", gl_draw_arrays, 3)?;
            define_method(agent, proto, "drawElements", gl_draw_elements, 4)?;
            define_method(agent, proto, "readPixels", gl_read_pixels, 7)?;

            define_method(agent, proto, "createTexture", gl_create_texture, 0)?;
            define_method(agent, proto, "bindTexture", gl_bind_texture, 2)?;
            define_method(agent, proto, "activeTexture", gl_active_texture, 1)?;
            define_method(agent, proto, "texImage2D", gl_tex_image_2d, 9)?;
            define_method(agent, proto, "texParameteri", gl_tex_parameteri, 3)?;
            define_method(agent, proto, "deleteTexture", gl_delete_texture, 1)?;

            define_method(agent, proto, "createFramebuffer", gl_create_framebuffer, 0)?;
            define_method(agent, proto, "bindFramebuffer", gl_bind_framebuffer, 2)?;
            define_method(
                agent,
                proto,
                "framebufferTexture2D",
                gl_framebuffer_texture_2d,
                5,
            )?;
            define_method(
                agent,
                proto,
                "checkFramebufferStatus",
                gl_check_framebuffer_status,
                1,
            )?;
            define_method(agent, proto, "deleteFramebuffer", gl_delete_framebuffer, 1)?;
            Ok(())
        },
    )?;
    define_ctor_constants(agent, WEBGL_CONTEXT)?;

    // WebGL2RenderingContext (WebGL 2.0, inherits from WebGLRenderingContext)
    install_interface(
        agent,
        WEBGL2_CONTEXT,
        Some(WEBGL_CONTEXT),
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_constants(agent, proto)?;
            define_method(agent, proto, "createVertexArray", gl_create_vertex_array, 0)?;
            define_method(agent, proto, "bindVertexArray", gl_bind_vertex_array, 1)?;
            define_method(agent, proto, "deleteVertexArray", gl_delete_vertex_array, 1)?;
            define_method(agent, proto, "isVertexArray", gl_is_vertex_array, 1)?;
            Ok(())
        },
    )?;
    define_ctor_constants(agent, WEBGL2_CONTEXT)?;

    Ok(())
}

// ---- Helpers ---------------------------------------------------------------

fn this_gl(agent: &mut Agent, value: Value) -> JsResult<Rc<WebGlContextState>> {
    match value
        .as_object()
        .and_then(|o| agent.host_state::<WebGlContextState>(o, WEBGL_CONTEXT))
    {
        Some(st) => Ok(st),
        None => agent.type_error("expected a WebGLRenderingContext receiver"),
    }
}

fn webgl_error_to_abrupt(agent: &mut Agent, err: WebGlError) -> Abrupt {
    match err {
        WebGlError::SecurityError => {
            match dom_exception::new(
                agent,
                "SecurityError",
                "The WebGL canvas has been tainted by cross-origin data",
            ) {
                Ok(v) => Abrupt::Throw(v),
                Err(a) => a,
            }
        }
        other => agent.throw(
            rustic_js::runtime::ErrorKind::RangeError,
            &other.to_string(),
        ),
    }
}

fn wrap_handle<T: 'static>(agent: &mut Agent, iface: &'static str, data: T) -> JsResult<Value> {
    let proto = prototype(agent, iface)?;
    let obj = agent.new_host_state(iface, proto, data, 0)?;
    Ok(Value::object(obj))
}

fn unwrap_shader(agent: &Agent, val: Value) -> Option<ShaderId> {
    val.as_object()
        .and_then(|o| agent.host_state::<ShaderHandle>(o, WEBGL_SHADER))
        .map(|h| h.0)
}

fn unwrap_program(agent: &Agent, val: Value) -> Option<ProgramId> {
    val.as_object()
        .and_then(|o| agent.host_state::<ProgramHandle>(o, WEBGL_PROGRAM))
        .map(|h| h.0)
}

fn unwrap_buffer(agent: &Agent, val: Value) -> Option<BufferId> {
    val.as_object()
        .and_then(|o| agent.host_state::<BufferHandle>(o, WEBGL_BUFFER))
        .map(|h| h.0)
}

fn unwrap_texture(agent: &Agent, val: Value) -> Option<TextureId> {
    val.as_object()
        .and_then(|o| agent.host_state::<TextureHandle>(o, WEBGL_TEXTURE))
        .map(|h| h.0)
}

fn unwrap_framebuffer(agent: &Agent, val: Value) -> Option<FramebufferId> {
    val.as_object()
        .and_then(|o| agent.host_state::<FramebufferHandle>(o, WEBGL_FRAMEBUFFER))
        .map(|h| h.0)
}

fn unwrap_vao(agent: &Agent, val: Value) -> Option<VertexArrayId> {
    val.as_object()
        .and_then(|o| agent.host_state::<VaoHandle>(o, WEBGL_VAO))
        .map(|h| h.0)
}

fn unwrap_uniform_loc(agent: &Agent, val: Value) -> Option<UniformLocation> {
    val.as_object()
        .and_then(|o| agent.host_state::<UniformLocationHandle>(o, WEBGL_UNIFORM_LOCATION))
        .map(|h| h.0.clone())
}

fn arg_u32(agent: &mut Agent, args: &[Value], idx: usize) -> JsResult<u32> {
    let v = args.get(idx).copied().unwrap_or(Value::UNDEFINED);
    to_unsigned_long(agent, v, IntegerConversion::Wrap)
}

fn arg_i32(agent: &mut Agent, args: &[Value], idx: usize) -> JsResult<i32> {
    let v = args.get(idx).copied().unwrap_or(Value::UNDEFINED);
    to_long(agent, v, IntegerConversion::Wrap)
}

fn arg_f32(agent: &mut Agent, args: &[Value], idx: usize) -> JsResult<f32> {
    let v = args.get(idx).copied().unwrap_or(Value::UNDEFINED);
    Ok(agent.to_number(v)? as f32)
}

fn arg_bool(agent: &mut Agent, args: &[Value], idx: usize) -> bool {
    let v = args.get(idx).copied().unwrap_or(Value::UNDEFINED);
    agent.to_boolean(v)
}

// ---- Getters & General Queries ---------------------------------------------

fn gl_get_canvas(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    Ok(st.canvas_obj)
}

fn gl_get_drawing_buffer_width(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let w = st.ctx.borrow().width();
    Ok(Value::number(f64::from(w)))
}

fn gl_get_drawing_buffer_height(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let h = st.ctx.borrow().height();
    Ok(Value::number(f64::from(h)))
}

fn gl_get_error(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let err = st.ctx.borrow_mut().get_error();
    Ok(Value::number(f64::from(err)))
}

fn gl_is_context_lost(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let lost = st.ctx.borrow().is_context_lost();
    Ok(Value::boolean(lost))
}

fn gl_get_parameter(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let pname = arg_u32(agent, args, 0)?;
    let val = st.ctx.borrow_mut().get_parameter(pname);
    match val {
        ParameterValue::String(s) => agent.string(&s),
        ParameterValue::Int(i) => Ok(Value::number(f64::from(i))),
        ParameterValue::Float(f) => Ok(Value::number(f64::from(f))),
        ParameterValue::Bool(b) => Ok(Value::boolean(b)),
        ParameterValue::Null => Ok(Value::NULL),
        ParameterValue::Int2(arr) => {
            let js_arr = agent.new_array()?;
            for (i, &n) in arr.iter().enumerate() {
                agent.set(
                    js_arr,
                    PropertyKey::Index(i as u32),
                    Value::number(f64::from(n)),
                    true,
                )?;
            }
            Ok(Value::object(js_arr))
        }
        ParameterValue::Int4(arr) => {
            let js_arr = agent.new_array()?;
            for (i, &n) in arr.iter().enumerate() {
                agent.set(
                    js_arr,
                    PropertyKey::Index(i as u32),
                    Value::number(f64::from(n)),
                    true,
                )?;
            }
            Ok(Value::object(js_arr))
        }
        ParameterValue::Float4(arr) => {
            let js_arr = agent.new_array()?;
            for (i, &n) in arr.iter().enumerate() {
                agent.set(
                    js_arr,
                    PropertyKey::Index(i as u32),
                    Value::number(f64::from(n)),
                    true,
                )?;
            }
            Ok(Value::object(js_arr))
        }
    }
}

// ---- Pipeline State --------------------------------------------------------

fn gl_viewport(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let x = arg_i32(agent, args, 0)?;
    let y = arg_i32(agent, args, 1)?;
    let w = arg_i32(agent, args, 2)?;
    let h = arg_i32(agent, args, 3)?;
    st.ctx.borrow_mut().viewport(x, y, w, h);
    Ok(Value::UNDEFINED)
}

fn gl_scissor(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let x = arg_i32(agent, args, 0)?;
    let y = arg_i32(agent, args, 1)?;
    let w = arg_i32(agent, args, 2)?;
    let h = arg_i32(agent, args, 3)?;
    st.ctx.borrow_mut().scissor(x, y, w, h);
    Ok(Value::UNDEFINED)
}

fn gl_clear_color(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let r = arg_f32(agent, args, 0)?;
    let g = arg_f32(agent, args, 1)?;
    let b = arg_f32(agent, args, 2)?;
    let a = arg_f32(agent, args, 3)?;
    st.ctx.borrow_mut().clear_color(r, g, b, a);
    Ok(Value::UNDEFINED)
}

fn gl_clear_depth(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let d = arg_f32(agent, args, 0)?;
    st.ctx.borrow_mut().clear_depth(d);
    Ok(Value::UNDEFINED)
}

fn gl_clear(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let mask = arg_u32(agent, args, 0)?;
    st.ctx.borrow_mut().clear(mask);
    Ok(Value::UNDEFINED)
}

fn gl_enable(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let cap = arg_u32(agent, args, 0)?;
    st.ctx.borrow_mut().enable(cap);
    Ok(Value::UNDEFINED)
}

fn gl_disable(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let cap = arg_u32(agent, args, 0)?;
    st.ctx.borrow_mut().disable(cap);
    Ok(Value::UNDEFINED)
}

fn gl_blend_func(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let s = arg_u32(agent, args, 0)?;
    let d = arg_u32(agent, args, 1)?;
    st.ctx.borrow_mut().blend_func(s, d);
    Ok(Value::UNDEFINED)
}

fn gl_depth_func(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let f = arg_u32(agent, args, 0)?;
    st.ctx.borrow_mut().depth_func(f);
    Ok(Value::UNDEFINED)
}

fn gl_cull_face(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let m = arg_u32(agent, args, 0)?;
    st.ctx.borrow_mut().cull_face(m);
    Ok(Value::UNDEFINED)
}

fn gl_front_face(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let m = arg_u32(agent, args, 0)?;
    st.ctx.borrow_mut().front_face(m);
    Ok(Value::UNDEFINED)
}

// ---- Shaders ---------------------------------------------------------------

fn gl_create_shader(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let kind = arg_u32(agent, args, 0)?;
    let id = st.ctx.borrow_mut().create_shader(kind);
    match id {
        Some(id) => wrap_handle(agent, WEBGL_SHADER, ShaderHandle(id)),
        None => Ok(Value::NULL),
    }
}

fn gl_shader_source(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let shader_val = required_arg(agent, args, 0)?;
    let src_val = required_arg(agent, args, 1)?;
    let src_str = coerce_string(agent, src_val)?;
    let src_text = agent.heap.string(src_str).to_text();
    if let Some(id) = unwrap_shader(agent, shader_val) {
        st.ctx.borrow_mut().shader_source(id, &src_text);
    }
    Ok(Value::UNDEFINED)
}

fn gl_compile_shader(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let shader_val = required_arg(agent, args, 0)?;
    if let Some(id) = unwrap_shader(agent, shader_val) {
        st.ctx.borrow_mut().compile_shader(id);
    }
    Ok(Value::UNDEFINED)
}

fn gl_get_shader_parameter(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let shader_val = required_arg(agent, args, 0)?;
    let pname = arg_u32(agent, args, 1)?;
    let Some(id) = unwrap_shader(agent, shader_val) else {
        return Ok(Value::NULL);
    };
    match st.ctx.borrow_mut().get_shader_parameter(id, pname) {
        Some(b) => Ok(Value::boolean(b)),
        None => Ok(Value::NULL),
    }
}

fn gl_get_shader_info_log(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let shader_val = required_arg(agent, args, 0)?;
    let Some(id) = unwrap_shader(agent, shader_val) else {
        return Ok(Value::NULL);
    };
    let log = st.ctx.borrow_mut().get_shader_info_log(id);
    match log {
        Some(s) => agent.string(&s),
        None => Ok(Value::NULL),
    }
}

fn gl_delete_shader(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    if let Some(val) = args.first().copied() {
        if let Some(id) = unwrap_shader(agent, val) {
            st.ctx.borrow_mut().delete_shader(id);
        }
    }
    Ok(Value::UNDEFINED)
}

// ---- Programs & Uniforms ---------------------------------------------------

fn gl_create_program(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let id = st.ctx.borrow_mut().create_program();
    match id {
        Some(id) => wrap_handle(agent, WEBGL_PROGRAM, ProgramHandle(id)),
        None => Ok(Value::NULL),
    }
}

fn gl_attach_shader(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let prog_val = required_arg(agent, args, 0)?;
    let shader_val = required_arg(agent, args, 1)?;
    if let (Some(p), Some(s)) = (
        unwrap_program(agent, prog_val),
        unwrap_shader(agent, shader_val),
    ) {
        st.ctx.borrow_mut().attach_shader(p, s);
    }
    Ok(Value::UNDEFINED)
}

fn gl_link_program(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let prog_val = required_arg(agent, args, 0)?;
    if let Some(p) = unwrap_program(agent, prog_val) {
        st.ctx.borrow_mut().link_program(p);
    }
    Ok(Value::UNDEFINED)
}

fn gl_use_program(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let prog_val = args.first().copied().unwrap_or(Value::NULL);
    let pid = if prog_val.is_nullish() {
        None
    } else {
        unwrap_program(agent, prog_val)
    };
    st.ctx.borrow_mut().use_program(pid);
    Ok(Value::UNDEFINED)
}

fn gl_get_program_parameter(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let prog_val = required_arg(agent, args, 0)?;
    let pname = arg_u32(agent, args, 1)?;
    let Some(p) = unwrap_program(agent, prog_val) else {
        return Ok(Value::NULL);
    };
    match st.ctx.borrow_mut().get_program_parameter(p, pname) {
        Some(b) => Ok(Value::boolean(b)),
        None => Ok(Value::NULL),
    }
}

fn gl_get_program_info_log(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let prog_val = required_arg(agent, args, 0)?;
    let Some(p) = unwrap_program(agent, prog_val) else {
        return Ok(Value::NULL);
    };
    let log = st.ctx.borrow_mut().get_program_info_log(p);
    match log {
        Some(s) => agent.string(&s),
        None => Ok(Value::NULL),
    }
}

fn gl_delete_program(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    if let Some(val) = args.first().copied() {
        if let Some(p) = unwrap_program(agent, val) {
            st.ctx.borrow_mut().delete_program(p);
        }
    }
    Ok(Value::UNDEFINED)
}

fn gl_get_attrib_location(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let prog_val = required_arg(agent, args, 0)?;
    let name_val = required_arg(agent, args, 1)?;
    let name_str = coerce_string(agent, name_val)?;
    let name = agent.heap.string(name_str).to_text();
    let Some(p) = unwrap_program(agent, prog_val) else {
        return Ok(Value::number(-1.0));
    };
    let loc = st.ctx.borrow_mut().get_attrib_location(p, &name);
    Ok(Value::number(f64::from(loc)))
}

fn gl_get_uniform_location(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let prog_val = required_arg(agent, args, 0)?;
    let name_val = required_arg(agent, args, 1)?;
    let name_str = coerce_string(agent, name_val)?;
    let name = agent.heap.string(name_str).to_text();
    let Some(p) = unwrap_program(agent, prog_val) else {
        return Ok(Value::NULL);
    };
    let loc = st.ctx.borrow_mut().get_uniform_location(p, &name);
    match loc {
        Some(u) => wrap_handle(agent, WEBGL_UNIFORM_LOCATION, UniformLocationHandle(u)),
        None => Ok(Value::NULL),
    }
}

fn gl_uniform1f(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let loc_val = args.first().copied().unwrap_or(Value::NULL);
    let x = arg_f32(agent, args, 1)?;
    if let Some(loc) = unwrap_uniform_loc(agent, loc_val) {
        st.ctx.borrow_mut().uniform1f(&loc, x);
    }
    Ok(Value::UNDEFINED)
}

fn gl_uniform2f(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let loc_val = args.first().copied().unwrap_or(Value::NULL);
    let x = arg_f32(agent, args, 1)?;
    let y = arg_f32(agent, args, 2)?;
    if let Some(loc) = unwrap_uniform_loc(agent, loc_val) {
        st.ctx.borrow_mut().uniform2f(&loc, x, y);
    }
    Ok(Value::UNDEFINED)
}

fn gl_uniform3f(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let loc_val = args.first().copied().unwrap_or(Value::NULL);
    let x = arg_f32(agent, args, 1)?;
    let y = arg_f32(agent, args, 2)?;
    let z = arg_f32(agent, args, 3)?;
    if let Some(loc) = unwrap_uniform_loc(agent, loc_val) {
        st.ctx.borrow_mut().uniform3f(&loc, x, y, z);
    }
    Ok(Value::UNDEFINED)
}

fn gl_uniform4f(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let loc_val = args.first().copied().unwrap_or(Value::NULL);
    let x = arg_f32(agent, args, 1)?;
    let y = arg_f32(agent, args, 2)?;
    let z = arg_f32(agent, args, 3)?;
    let w = arg_f32(agent, args, 4)?;
    if let Some(loc) = unwrap_uniform_loc(agent, loc_val) {
        st.ctx.borrow_mut().uniform4f(&loc, x, y, z, w);
    }
    Ok(Value::UNDEFINED)
}

fn gl_uniform1i(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let loc_val = args.first().copied().unwrap_or(Value::NULL);
    let x = arg_i32(agent, args, 1)?;
    if let Some(loc) = unwrap_uniform_loc(agent, loc_val) {
        st.ctx.borrow_mut().uniform1i(&loc, x);
    }
    Ok(Value::UNDEFINED)
}

fn gl_uniform_matrix4fv(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let loc_val = args.first().copied().unwrap_or(Value::NULL);
    let transpose = arg_bool(agent, args, 1);
    let data_val = required_arg(agent, args, 2)?;
    let mut floats = Vec::with_capacity(16);

    if let Ok(source) = agent.web_buffer_source(data_val) {
        let bytes = agent.web_buffer_bytes(source);
        let count = (bytes.len() / 4).min(16);
        for i in 0..count {
            let b = i * 4;
            floats.push(f32::from_le_bytes([
                bytes[b],
                bytes[b + 1],
                bytes[b + 2],
                bytes[b + 3],
            ]));
        }
    } else if let Some(obj) = data_val.as_object() {
        let len_key = agent.heap.key("length")?;
        let len_val = agent.get(obj, len_key)?;
        let len = (agent.to_number(len_val)? as usize).min(16);
        for i in 0..len {
            let elem = agent.get(obj, PropertyKey::Index(i as u32))?;
            floats.push(agent.to_number(elem)? as f32);
        }
    } else {
        return agent.type_error("uniformMatrix4fv value must be a Float32Array or Array");
    }

    if let Some(loc) = unwrap_uniform_loc(agent, loc_val) {
        st.ctx
            .borrow_mut()
            .uniform_matrix4fv(&loc, transpose, &floats);
    }
    Ok(Value::UNDEFINED)
}

// ---- Buffers ---------------------------------------------------------------

fn gl_create_buffer(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let id = st.ctx.borrow_mut().create_buffer();
    match id {
        Some(id) => wrap_handle(agent, WEBGL_BUFFER, BufferHandle(id)),
        None => Ok(Value::NULL),
    }
}

fn gl_bind_buffer(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let target = arg_u32(agent, args, 0)?;
    let buf_val = args.get(1).copied().unwrap_or(Value::NULL);
    let bid = if buf_val.is_nullish() {
        None
    } else {
        unwrap_buffer(agent, buf_val)
    };
    st.ctx.borrow_mut().bind_buffer(target, bid);
    Ok(Value::UNDEFINED)
}

fn gl_buffer_data(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let target = arg_u32(agent, args, 0)?;
    let data_or_size = required_arg(agent, args, 1)?;
    let usage = arg_u32(agent, args, 2)?;

    if data_or_size.as_number().is_some() {
        let size_num = agent.to_number(data_or_size)?;
        if !size_num.is_finite() || size_num < 0.0 {
            st.ctx.borrow_mut().buffer_data(target, &[], usage);
            return Ok(Value::UNDEFINED);
        }
        let max_bytes = st.ctx.borrow().limits().max_buffer_bytes;
        let requested = size_num as usize;
        if requested > max_bytes {
            // Trigger OUT_OF_MEMORY via a slice exceeding budget without allocating `requested`.
            let dummy = vec![0u8; max_bytes.saturating_add(1)];
            st.ctx.borrow_mut().buffer_data(target, &dummy, usage);
            return Ok(Value::UNDEFINED);
        }
        let zeros = vec![0u8; requested];
        st.ctx.borrow_mut().buffer_data(target, &zeros, usage);
        return Ok(Value::UNDEFINED);
    }

    if data_or_size.is_nullish() {
        st.ctx.borrow_mut().buffer_data(target, &[], usage);
        return Ok(Value::UNDEFINED);
    }

    let source = agent.web_buffer_source(data_or_size)?;
    let bytes = agent.web_buffer_bytes(source).to_vec();
    st.ctx.borrow_mut().buffer_data(target, &bytes, usage);
    Ok(Value::UNDEFINED)
}

fn gl_buffer_sub_data(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let target = arg_u32(agent, args, 0)?;
    let offset = arg_i32(agent, args, 1)?;
    let data_val = required_arg(agent, args, 2)?;
    if offset < 0 {
        return Ok(Value::UNDEFINED);
    }
    let source = agent.web_buffer_source(data_val)?;
    let bytes = agent.web_buffer_bytes(source).to_vec();
    st.ctx
        .borrow_mut()
        .buffer_sub_data(target, offset as usize, &bytes);
    Ok(Value::UNDEFINED)
}

fn gl_delete_buffer(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    if let Some(val) = args.first().copied() {
        if let Some(id) = unwrap_buffer(agent, val) {
            st.ctx.borrow_mut().delete_buffer(id);
        }
    }
    Ok(Value::UNDEFINED)
}

// ---- Vertex Attributes & VAOs ----------------------------------------------

fn gl_enable_vertex_attrib_array(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let index = arg_u32(agent, args, 0)?;
    st.ctx.borrow_mut().enable_vertex_attrib_array(index);
    Ok(Value::UNDEFINED)
}

fn gl_disable_vertex_attrib_array(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let index = arg_u32(agent, args, 0)?;
    st.ctx.borrow_mut().disable_vertex_attrib_array(index);
    Ok(Value::UNDEFINED)
}

fn gl_vertex_attrib_pointer(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let index = arg_u32(agent, args, 0)?;
    let size = arg_i32(agent, args, 1)?;
    let data_type = arg_u32(agent, args, 2)?;
    let normalized = arg_bool(agent, args, 3);
    let stride = arg_i32(agent, args, 4)?;
    let offset = arg_i32(agent, args, 5)?;
    if offset < 0 {
        return Ok(Value::UNDEFINED);
    }
    st.ctx.borrow_mut().vertex_attrib_pointer(
        index,
        size,
        data_type,
        normalized,
        stride,
        offset as usize,
    );
    Ok(Value::UNDEFINED)
}

fn gl_create_vertex_array(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let id = st.ctx.borrow_mut().create_vertex_array();
    match id {
        Some(id) => wrap_handle(agent, WEBGL_VAO, VaoHandle(id)),
        None => Ok(Value::NULL),
    }
}

fn gl_bind_vertex_array(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let val = args.first().copied().unwrap_or(Value::NULL);
    let vid = if val.is_nullish() {
        None
    } else {
        unwrap_vao(agent, val)
    };
    st.ctx.borrow_mut().bind_vertex_array(vid);
    Ok(Value::UNDEFINED)
}

fn gl_delete_vertex_array(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    if let Some(val) = args.first().copied() {
        if let Some(id) = unwrap_vao(agent, val) {
            st.ctx.borrow_mut().delete_vertex_array(id);
        }
    }
    Ok(Value::UNDEFINED)
}

fn gl_is_vertex_array(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let Some(val) = args.first().copied() else {
        return Ok(Value::boolean(false));
    };
    let Some(id) = unwrap_vao(agent, val) else {
        return Ok(Value::boolean(false));
    };
    Ok(Value::boolean(st.ctx.borrow().is_vertex_array(id)))
}

// ---- Drawing & Readback ----------------------------------------------------

fn gl_draw_arrays(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let mode = arg_u32(agent, args, 0)?;
    let first = arg_i32(agent, args, 1)?;
    let count = arg_i32(agent, args, 2)?;
    st.ctx.borrow_mut().draw_arrays(mode, first, count);
    Ok(Value::UNDEFINED)
}

fn gl_draw_elements(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let mode = arg_u32(agent, args, 0)?;
    let count = arg_i32(agent, args, 1)?;
    let index_type = arg_u32(agent, args, 2)?;
    let offset = arg_i32(agent, args, 3)?;
    if offset < 0 {
        return Ok(Value::UNDEFINED);
    }
    st.ctx
        .borrow_mut()
        .draw_elements(mode, count, index_type, offset as usize);
    Ok(Value::UNDEFINED)
}

fn gl_read_pixels(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let x = arg_i32(agent, args, 0)?;
    let y = arg_i32(agent, args, 1)?;
    let width = arg_i32(agent, args, 2)?;
    let height = arg_i32(agent, args, 3)?;
    let format = arg_u32(agent, args, 4)?;
    let pixel_type = arg_u32(agent, args, 5)?;
    let dst_val = required_arg(agent, args, 6)?;

    let Some(view) = agent.web_view(dst_val) else {
        return agent.type_error("readPixels destination must be an ArrayBufferView");
    };
    let pixels = st
        .ctx
        .borrow_mut()
        .read_pixels(x, y, width, height, format, pixel_type)
        .map_err(|e| webgl_error_to_abrupt(agent, e))?;

    if !pixels.is_empty() {
        let copy_len = pixels.len().min(view.byte_length);
        let owner = agent.intrinsics.global;
        let tmp_val = agent.new_web_array_buffer(owner, &pixels[..copy_len])?;
        let tmp_buf = tmp_val.as_object().expect("ArrayBuffer object");
        agent.copy_web_buffer_bytes(view.buffer, view.byte_offset, tmp_buf, 0, copy_len)?;
    }
    Ok(Value::UNDEFINED)
}

// ---- Textures --------------------------------------------------------------

fn gl_create_texture(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let id = st.ctx.borrow_mut().create_texture();
    match id {
        Some(id) => wrap_handle(agent, WEBGL_TEXTURE, TextureHandle(id)),
        None => Ok(Value::NULL),
    }
}

fn gl_bind_texture(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let target = arg_u32(agent, args, 0)?;
    let tex_val = args.get(1).copied().unwrap_or(Value::NULL);
    let tid = if tex_val.is_nullish() {
        None
    } else {
        unwrap_texture(agent, tex_val)
    };
    st.ctx.borrow_mut().bind_texture(target, tid);
    Ok(Value::UNDEFINED)
}

fn gl_active_texture(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let unit = arg_u32(agent, args, 0)?;
    st.ctx.borrow_mut().active_texture(unit);
    Ok(Value::UNDEFINED)
}

fn gl_tex_image_2d(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let target = arg_u32(agent, args, 0)?;
    let level = arg_i32(agent, args, 1)?;
    let internal_format = arg_u32(agent, args, 2)?;
    let width = arg_i32(agent, args, 3)?;
    let height = arg_i32(agent, args, 4)?;
    let border = arg_i32(agent, args, 5)?;
    let format = arg_u32(agent, args, 6)?;
    let pixel_type = arg_u32(agent, args, 7)?;
    let pixels_val = args.get(8).copied().unwrap_or(Value::NULL);

    let pixel_bytes = if pixels_val.is_nullish() {
        None
    } else {
        let source = agent.web_buffer_source(pixels_val)?;
        Some(agent.web_buffer_bytes(source).to_vec())
    };
    st.ctx.borrow_mut().tex_image_2d(
        target,
        level,
        internal_format,
        width,
        height,
        border,
        format,
        pixel_type,
        pixel_bytes.as_deref(),
    );
    Ok(Value::UNDEFINED)
}

fn gl_tex_parameteri(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let target = arg_u32(agent, args, 0)?;
    let pname = arg_u32(agent, args, 1)?;
    let param = arg_i32(agent, args, 2)?;
    st.ctx.borrow_mut().tex_parameteri(target, pname, param);
    Ok(Value::UNDEFINED)
}

fn gl_delete_texture(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    if let Some(val) = args.first().copied() {
        if let Some(id) = unwrap_texture(agent, val) {
            st.ctx.borrow_mut().delete_texture(id);
        }
    }
    Ok(Value::UNDEFINED)
}

// ---- Framebuffers ----------------------------------------------------------

fn gl_create_framebuffer(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let id = st.ctx.borrow_mut().create_framebuffer();
    match id {
        Some(id) => wrap_handle(agent, WEBGL_FRAMEBUFFER, FramebufferHandle(id)),
        None => Ok(Value::NULL),
    }
}

fn gl_bind_framebuffer(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let target = arg_u32(agent, args, 0)?;
    let fbo_val = args.get(1).copied().unwrap_or(Value::NULL);
    let fid = if fbo_val.is_nullish() {
        None
    } else {
        unwrap_framebuffer(agent, fbo_val)
    };
    st.ctx.borrow_mut().bind_framebuffer(target, fid);
    Ok(Value::UNDEFINED)
}

fn gl_framebuffer_texture_2d(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let target = arg_u32(agent, args, 0)?;
    let attachment = arg_u32(agent, args, 1)?;
    let textarget = arg_u32(agent, args, 2)?;
    let tex_val = args.get(3).copied().unwrap_or(Value::NULL);
    let level = arg_i32(agent, args, 4)?;
    let tid = if tex_val.is_nullish() {
        None
    } else {
        unwrap_texture(agent, tex_val)
    };
    st.ctx
        .borrow_mut()
        .framebuffer_texture_2d(target, attachment, textarget, tid, level);
    Ok(Value::UNDEFINED)
}

fn gl_check_framebuffer_status(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    let target = arg_u32(agent, args, 0)?;
    let status = st.ctx.borrow_mut().check_framebuffer_status(target);
    Ok(Value::number(f64::from(status)))
}

fn gl_delete_framebuffer(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st = this_gl(agent, this)?;
    if let Some(val) = args.first().copied() {
        if let Some(id) = unwrap_framebuffer(agent, val) {
            st.ctx.borrow_mut().delete_framebuffer(id);
        }
    }
    Ok(Value::UNDEFINED)
}
