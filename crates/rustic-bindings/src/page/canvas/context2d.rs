//! `CanvasRenderingContext2D` and `OffscreenCanvasRenderingContext2D` bindings
//! backed by `rustic_raster::canvas::Canvas2d`.

use std::cell::RefCell;
use std::rc::Rc;

use rustic_js::runtime::{Abrupt, Agent, JsResult, ObjectId, Value};
use rustic_paint::Srgba;
use rustic_raster::canvas::{
    Affine2D, CanvasPaint, CanvasPattern, ConicGradient, FillRule, LinearGradient, RadialGradient,
};

use super::super::events::{define_method, with_root};
use super::super::{illegal_constructor, install_interface, prototype, required_arg};
use super::{
    accessor, canvas_error_to_abrupt, gradient_state, image_bitmap_state, image_data_state,
    new_gradient, new_image_data_from_bytes, new_pattern, new_text_metrics, parse_matrix_2d,
    parse_radii, parse_repeat, path2d_state, pattern_state, read_image_data_bytes,
    resolve_canvas_source, CanvasBacking, GradientKind, CONTEXT_2D, OFFSCREEN_CONTEXT_2D,
};
use crate::dom_exception;
use crate::webidl::{coerce_string, to_long, IntegerConversion};

struct Context2dState {
    canvas_obj: Value,
    backing: Rc<CanvasBacking>,
    fill_style_val: RefCell<Value>,
    stroke_style_val: RefCell<Value>,
    font_str: RefCell<String>,
    letter_spacing_str: RefCell<String>,
    shadow_color_str: RefCell<String>,
}

fn trace_context2d(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    if let Some(ctx) = state.downcast_ref::<Context2dState>() {
        visit(ctx.canvas_obj);
        visit(*ctx.fill_style_val.borrow());
        visit(*ctx.stroke_style_val.borrow());
    }
}

pub(super) fn new_context(
    agent: &mut Agent,
    interface: &'static str,
    canvas_obj: Value,
    backing: Rc<CanvasBacking>,
) -> JsResult<Value> {
    let black = agent.string("#000000")?;
    let proto = prototype(agent, interface)?;
    let obj = agent.new_traced_host_state(
        CONTEXT_2D,
        proto,
        Context2dState {
            canvas_obj,
            backing,
            fill_style_val: RefCell::new(black),
            stroke_style_val: RefCell::new(black),
            font_str: RefCell::new("10px sans-serif".to_owned()),
            letter_spacing_str: RefCell::new("0px".to_owned()),
            shadow_color_str: RefCell::new("rgba(0, 0, 0, 0)".to_owned()),
        },
        0,
        Some(trace_context2d),
    )?;
    Ok(Value::object(obj))
}

fn this_ctx(agent: &mut Agent, value: Value) -> JsResult<Rc<Context2dState>> {
    match value
        .as_object()
        .and_then(|o| agent.host_state::<Context2dState>(o, CONTEXT_2D))
    {
        Some(c) => Ok(c),
        None => agent.type_error("expected a CanvasRenderingContext2D"),
    }
}

fn install_2d_members(agent: &mut Agent, proto: ObjectId) -> JsResult<()> {
    // Properties (accessors)
    accessor(agent, proto, "fillStyle", get_fill_style, set_fill_style)?;
    accessor(
        agent,
        proto,
        "strokeStyle",
        get_stroke_style,
        set_stroke_style,
    )?;
    accessor(
        agent,
        proto,
        "globalAlpha",
        get_global_alpha,
        set_global_alpha,
    )?;
    accessor(
        agent,
        proto,
        "globalCompositeOperation",
        get_composite_op,
        set_composite_op,
    )?;
    accessor(agent, proto, "lineWidth", get_line_width, set_line_width)?;
    accessor(agent, proto, "lineCap", get_line_cap, set_line_cap)?;
    accessor(agent, proto, "lineJoin", get_line_join, set_line_join)?;
    accessor(agent, proto, "miterLimit", get_miter_limit, set_miter_limit)?;
    accessor(
        agent,
        proto,
        "lineDashOffset",
        get_line_dash_offset,
        set_line_dash_offset,
    )?;
    accessor(
        agent,
        proto,
        "shadowOffsetX",
        get_shadow_offset_x,
        set_shadow_offset_x,
    )?;
    accessor(
        agent,
        proto,
        "shadowOffsetY",
        get_shadow_offset_y,
        set_shadow_offset_y,
    )?;
    accessor(agent, proto, "shadowBlur", get_shadow_blur, set_shadow_blur)?;
    accessor(
        agent,
        proto,
        "shadowColor",
        get_shadow_color,
        set_shadow_color,
    )?;
    accessor(agent, proto, "font", get_font, set_font)?;
    accessor(agent, proto, "textAlign", get_text_align, set_text_align)?;
    accessor(
        agent,
        proto,
        "textBaseline",
        get_text_baseline,
        set_text_baseline,
    )?;
    accessor(agent, proto, "direction", get_direction, set_direction)?;
    accessor(
        agent,
        proto,
        "letterSpacing",
        get_letter_spacing,
        set_letter_spacing,
    )?;
    accessor(
        agent,
        proto,
        "imageSmoothingEnabled",
        get_smoothing_enabled,
        set_smoothing_enabled,
    )?;
    accessor(
        agent,
        proto,
        "imageSmoothingQuality",
        get_smoothing_quality,
        set_smoothing_quality,
    )?;

    // State
    define_method(agent, proto, "save", ctx_save, 0)?;
    define_method(agent, proto, "restore", ctx_restore, 0)?;
    define_method(agent, proto, "reset", ctx_reset, 0)?;
    define_method(agent, proto, "isContextLost", ctx_is_context_lost, 0)?;

    // Transforms
    define_method(agent, proto, "scale", ctx_scale, 2)?;
    define_method(agent, proto, "rotate", ctx_rotate, 1)?;
    define_method(agent, proto, "translate", ctx_translate, 2)?;
    define_method(agent, proto, "transform", ctx_transform, 6)?;
    define_method(agent, proto, "setTransform", ctx_set_transform, 0)?;
    define_method(agent, proto, "resetTransform", ctx_reset_transform, 0)?;
    define_method(agent, proto, "getTransform", ctx_get_transform, 0)?;

    // Rects
    define_method(agent, proto, "clearRect", ctx_clear_rect, 4)?;
    define_method(agent, proto, "fillRect", ctx_fill_rect, 4)?;
    define_method(agent, proto, "strokeRect", ctx_stroke_rect, 4)?;

    // Paths
    define_method(agent, proto, "beginPath", ctx_begin_path, 0)?;
    define_method(agent, proto, "closePath", ctx_close_path, 0)?;
    define_method(agent, proto, "moveTo", ctx_move_to, 2)?;
    define_method(agent, proto, "lineTo", ctx_line_to, 2)?;
    define_method(agent, proto, "quadraticCurveTo", ctx_quadratic, 4)?;
    define_method(agent, proto, "bezierCurveTo", ctx_bezier, 6)?;
    define_method(agent, proto, "arcTo", ctx_arc_to, 5)?;
    define_method(agent, proto, "rect", ctx_rect, 4)?;
    define_method(agent, proto, "roundRect", ctx_round_rect, 4)?;
    define_method(agent, proto, "arc", ctx_arc, 5)?;
    define_method(agent, proto, "ellipse", ctx_ellipse, 7)?;

    // Fill, stroke, clip, hit-testing
    define_method(agent, proto, "fill", ctx_fill, 0)?;
    define_method(agent, proto, "stroke", ctx_stroke, 0)?;
    define_method(agent, proto, "clip", ctx_clip, 0)?;
    define_method(agent, proto, "isPointInPath", ctx_is_point_in_path, 2)?;
    define_method(agent, proto, "isPointInStroke", ctx_is_point_in_stroke, 2)?;

    // Line dash
    define_method(agent, proto, "setLineDash", ctx_set_line_dash, 1)?;
    define_method(agent, proto, "getLineDash", ctx_get_line_dash, 0)?;

    // Gradients & patterns
    define_method(
        agent,
        proto,
        "createLinearGradient",
        ctx_create_linear_gradient,
        4,
    )?;
    define_method(
        agent,
        proto,
        "createRadialGradient",
        ctx_create_radial_gradient,
        6,
    )?;
    define_method(
        agent,
        proto,
        "createConicGradient",
        ctx_create_conic_gradient,
        3,
    )?;
    define_method(agent, proto, "createPattern", ctx_create_pattern, 2)?;

    // Text
    define_method(agent, proto, "fillText", ctx_fill_text, 3)?;
    define_method(agent, proto, "strokeText", ctx_stroke_text, 3)?;
    define_method(agent, proto, "measureText", ctx_measure_text, 1)?;

    // Images & pixel data
    define_method(agent, proto, "drawImage", ctx_draw_image, 3)?;
    define_method(agent, proto, "createImageData", ctx_create_image_data, 1)?;
    define_method(agent, proto, "getImageData", ctx_get_image_data, 4)?;
    define_method(agent, proto, "putImageData", ctx_put_image_data, 3)
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        CONTEXT_2D,
        None,
        illegal_constructor,
        0,
        &[("canvas", "get canvas", ctx_canvas)],
        install_2d_members,
    )?;
    install_interface(
        agent,
        OFFSCREEN_CONTEXT_2D,
        None,
        illegal_constructor,
        0,
        &[("canvas", "get canvas", ctx_canvas)],
        install_2d_members,
    )
}

fn num(agent: &mut Agent, args: &[Value], i: usize) -> JsResult<f64> {
    let v = required_arg(agent, args, i)?;
    agent.to_number(v)
}

fn format_srgba(c: Srgba) -> String {
    if c.a == 255 {
        format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
    } else {
        let a = f64::from(c.a) / 255.0;
        format!("rgba({}, {}, {}, {:.6})", c.r, c.g, c.b, a)
    }
}

fn ctx_canvas(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(this_ctx(agent, this)?.canvas_obj)
}

// ---- Paint style properties ------------------------------------------------

fn apply_paint_style(
    agent: &mut Agent,
    ctx: &Context2dState,
    val: Value,
    is_fill: bool,
) -> JsResult<()> {
    if let Some(g) = gradient_state(agent, val) {
        let paint: CanvasPaint = match &*g.kind.borrow() {
            GradientKind::Linear(lg) => lg.clone().into(),
            GradientKind::Radial(rg) => rg.clone().into(),
            GradientKind::Conic(cg) => cg.clone().into(),
        };
        let mut canvas = ctx.backing.canvas.borrow_mut();
        if is_fill {
            canvas.set_fill_style(paint);
            *ctx.fill_style_val.borrow_mut() = val;
        } else {
            canvas.set_stroke_style(paint);
            *ctx.stroke_style_val.borrow_mut() = val;
        }
        return Ok(());
    }
    if let Some(p) = pattern_state(agent, val) {
        let paint: CanvasPaint = p.pattern.borrow().clone().into();
        let mut canvas = ctx.backing.canvas.borrow_mut();
        if is_fill {
            canvas.set_fill_style(paint);
            *ctx.fill_style_val.borrow_mut() = val;
        } else {
            canvas.set_stroke_style(paint);
            *ctx.stroke_style_val.borrow_mut() = val;
        }
        return Ok(());
    }
    let s = coerce_string(agent, val)?;
    let text = agent.heap.string(s).to_text();
    let ok = {
        let mut canvas = ctx.backing.canvas.borrow_mut();
        if is_fill {
            canvas.set_fill_style_css(&text)
        } else {
            canvas.set_stroke_style_css(&text)
        }
    };
    if ok {
        let serialized = {
            let canvas = ctx.backing.canvas.borrow();
            let style = if is_fill {
                canvas.fill_style()
            } else {
                canvas.stroke_style()
            };
            match style {
                CanvasPaint::Color(c) => format_srgba(*c),
                _ => text,
            }
        };
        let js_s = agent.string(&serialized)?;
        if is_fill {
            *ctx.fill_style_val.borrow_mut() = js_s;
        } else {
            *ctx.stroke_style_val.borrow_mut() = js_s;
        }
    }
    Ok(())
}

fn get_fill_style(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(*this_ctx(agent, this)?.fill_style_val.borrow())
}

fn set_fill_style(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let val = args.first().copied().unwrap_or(Value::UNDEFINED);
    apply_paint_style(agent, &ctx, val, true)?;
    Ok(Value::UNDEFINED)
}

fn get_stroke_style(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(*this_ctx(agent, this)?.stroke_style_val.borrow())
}

fn set_stroke_style(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let val = args.first().copied().unwrap_or(Value::UNDEFINED);
    apply_paint_style(agent, &ctx, val, false)?;
    Ok(Value::UNDEFINED)
}

// ---- Compositing, line, shadow, text, smoothing properties -----------------

fn get_global_alpha(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let a = ctx.backing.canvas.borrow().global_alpha();
    Ok(Value::number(f64::from(a)))
}

fn set_global_alpha(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let n = agent.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
    if n.is_finite() && (0.0..=1.0).contains(&n) {
        ctx.backing.canvas.borrow_mut().set_global_alpha(n as f32);
    }
    Ok(Value::UNDEFINED)
}

fn get_composite_op(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let name = ctx
        .backing
        .canvas
        .borrow()
        .global_composite_operation()
        .as_str();
    agent.string(name)
}

fn set_composite_op(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let s = coerce_string(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let name = agent.heap.string(s).to_text();
    ctx.backing
        .canvas
        .borrow_mut()
        .set_global_composite_operation_name(&name);
    Ok(Value::UNDEFINED)
}

fn get_line_width(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(
        this_ctx(agent, this)?.backing.canvas.borrow().line_width(),
    ))
}

fn set_line_width(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let n = agent.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
    ctx.backing.canvas.borrow_mut().set_line_width(n);
    Ok(Value::UNDEFINED)
}

fn get_line_cap(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let cap = this_ctx(agent, this)?.backing.canvas.borrow().line_cap();
    agent.string(cap.as_str())
}

fn set_line_cap(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let s = coerce_string(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    ctx.backing
        .canvas
        .borrow_mut()
        .set_line_cap_name(&agent.heap.string(s).to_text());
    Ok(Value::UNDEFINED)
}

fn get_line_join(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let join = this_ctx(agent, this)?.backing.canvas.borrow().line_join();
    agent.string(join.as_str())
}

fn set_line_join(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let s = coerce_string(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    ctx.backing
        .canvas
        .borrow_mut()
        .set_line_join_name(&agent.heap.string(s).to_text());
    Ok(Value::UNDEFINED)
}

fn get_miter_limit(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(
        this_ctx(agent, this)?.backing.canvas.borrow().miter_limit(),
    ))
}

fn set_miter_limit(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let n = agent.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
    ctx.backing.canvas.borrow_mut().set_miter_limit(n);
    Ok(Value::UNDEFINED)
}

fn get_line_dash_offset(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(
        this_ctx(agent, this)?
            .backing
            .canvas
            .borrow()
            .line_dash_offset(),
    ))
}

fn set_line_dash_offset(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let n = agent.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
    ctx.backing.canvas.borrow_mut().set_line_dash_offset(n);
    Ok(Value::UNDEFINED)
}

fn get_shadow_offset_x(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(
        this_ctx(agent, this)?
            .backing
            .canvas
            .borrow()
            .shadow_offset_x(),
    ))
}

fn set_shadow_offset_x(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let n = agent.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
    ctx.backing.canvas.borrow_mut().set_shadow_offset_x(n);
    Ok(Value::UNDEFINED)
}

fn get_shadow_offset_y(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(
        this_ctx(agent, this)?
            .backing
            .canvas
            .borrow()
            .shadow_offset_y(),
    ))
}

fn set_shadow_offset_y(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let n = agent.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
    ctx.backing.canvas.borrow_mut().set_shadow_offset_y(n);
    Ok(Value::UNDEFINED)
}

fn get_shadow_blur(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(
        this_ctx(agent, this)?.backing.canvas.borrow().shadow_blur(),
    ))
}

fn set_shadow_blur(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let n = agent.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
    ctx.backing.canvas.borrow_mut().set_shadow_blur(n);
    Ok(Value::UNDEFINED)
}

fn get_shadow_color(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = this_ctx(agent, this)?.shadow_color_str.borrow().clone();
    agent.string(&s)
}

fn set_shadow_color(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let s = coerce_string(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let text = agent.heap.string(s).to_text();
    let ok = ctx.backing.canvas.borrow_mut().set_shadow_color_css(&text);
    if ok {
        let c = ctx.backing.canvas.borrow().shadow_color();
        *ctx.shadow_color_str.borrow_mut() = format_srgba(c);
    }
    Ok(Value::UNDEFINED)
}

fn get_font(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = this_ctx(agent, this)?.font_str.borrow().clone();
    agent.string(&s)
}

fn set_font(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let s = coerce_string(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let text = agent.heap.string(s).to_text();
    if ctx.backing.canvas.borrow_mut().set_font(&text) {
        *ctx.font_str.borrow_mut() = text;
    }
    Ok(Value::UNDEFINED)
}

fn get_text_align(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let v = this_ctx(agent, this)?.backing.canvas.borrow().text_align();
    agent.string(v.as_str())
}

fn set_text_align(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let s = coerce_string(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    ctx.backing
        .canvas
        .borrow_mut()
        .set_text_align_name(&agent.heap.string(s).to_text());
    Ok(Value::UNDEFINED)
}

fn get_text_baseline(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let v = this_ctx(agent, this)?
        .backing
        .canvas
        .borrow()
        .text_baseline();
    agent.string(v.as_str())
}

fn set_text_baseline(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let s = coerce_string(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    ctx.backing
        .canvas
        .borrow_mut()
        .set_text_baseline_name(&agent.heap.string(s).to_text());
    Ok(Value::UNDEFINED)
}

fn get_direction(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let v = this_ctx(agent, this)?.backing.canvas.borrow().direction();
    agent.string(v.as_str())
}

fn set_direction(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let s = coerce_string(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    ctx.backing
        .canvas
        .borrow_mut()
        .set_direction_name(&agent.heap.string(s).to_text());
    Ok(Value::UNDEFINED)
}

fn get_letter_spacing(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = this_ctx(agent, this)?.letter_spacing_str.borrow().clone();
    agent.string(&s)
}

fn set_letter_spacing(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let s = coerce_string(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let text = agent.heap.string(s).to_text();
    if ctx
        .backing
        .canvas
        .borrow_mut()
        .set_letter_spacing_css(&text)
    {
        *ctx.letter_spacing_str.borrow_mut() = text;
    }
    Ok(Value::UNDEFINED)
}

fn get_smoothing_enabled(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(
        this_ctx(agent, this)?
            .backing
            .canvas
            .borrow()
            .image_smoothing_enabled(),
    ))
}

fn set_smoothing_enabled(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let b = agent.to_boolean(args.first().copied().unwrap_or(Value::UNDEFINED));
    ctx.backing
        .canvas
        .borrow_mut()
        .set_image_smoothing_enabled(b);
    Ok(Value::UNDEFINED)
}

fn get_smoothing_quality(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let q = this_ctx(agent, this)?
        .backing
        .canvas
        .borrow()
        .image_smoothing_quality();
    agent.string(q.as_str())
}

fn set_smoothing_quality(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let s = coerce_string(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    ctx.backing
        .canvas
        .borrow_mut()
        .set_image_smoothing_quality_name(&agent.heap.string(s).to_text());
    Ok(Value::UNDEFINED)
}

// ---- State & Transforms ----------------------------------------------------

fn ctx_save(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    this_ctx(agent, this)?
        .backing
        .canvas
        .borrow_mut()
        .save()
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

fn ctx_restore(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    ctx.backing.canvas.borrow_mut().restore();
    Ok(Value::UNDEFINED)
}

fn ctx_reset(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    ctx.backing.canvas.borrow_mut().reset();
    let black = agent.string("#000000")?;
    *ctx.fill_style_val.borrow_mut() = black;
    *ctx.stroke_style_val.borrow_mut() = black;
    *ctx.font_str.borrow_mut() = "10px sans-serif".to_owned();
    *ctx.letter_spacing_str.borrow_mut() = "0px".to_owned();
    *ctx.shadow_color_str.borrow_mut() = "rgba(0, 0, 0, 0)".to_owned();
    Ok(Value::UNDEFINED)
}

fn ctx_is_context_lost(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = this_ctx(agent, this)?;
    Ok(Value::boolean(false))
}

fn ctx_scale(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let (x, y) = (num(agent, args, 0)?, num(agent, args, 1)?);
    ctx.backing.canvas.borrow_mut().scale(x, y);
    Ok(Value::UNDEFINED)
}

fn ctx_rotate(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let angle = num(agent, args, 0)?;
    ctx.backing.canvas.borrow_mut().rotate(angle);
    Ok(Value::UNDEFINED)
}

fn ctx_translate(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let (x, y) = (num(agent, args, 0)?, num(agent, args, 1)?);
    ctx.backing.canvas.borrow_mut().translate(x, y);
    Ok(Value::UNDEFINED)
}

fn ctx_transform(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let (a, b, c, d, e, f) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
        num(agent, args, 4)?,
        num(agent, args, 5)?,
    );
    ctx.backing.canvas.borrow_mut().transform(a, b, c, d, e, f);
    Ok(Value::UNDEFINED)
}

fn ctx_set_transform(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    if args.len() >= 6 {
        let (a, b, c, d, e, f) = (
            num(agent, args, 0)?,
            num(agent, args, 1)?,
            num(agent, args, 2)?,
            num(agent, args, 3)?,
            num(agent, args, 4)?,
            num(agent, args, 5)?,
        );
        ctx.backing
            .canvas
            .borrow_mut()
            .set_transform(a, b, c, d, e, f);
    } else {
        let m = parse_matrix_2d(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
        ctx.backing.canvas.borrow_mut().set_transform_matrix(m);
    }
    Ok(Value::UNDEFINED)
}

fn ctx_reset_transform(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    this_ctx(agent, this)?
        .backing
        .canvas
        .borrow_mut()
        .reset_transform();
    Ok(Value::UNDEFINED)
}

fn ctx_get_transform(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let m: Affine2D = this_ctx(agent, this)?
        .backing
        .canvas
        .borrow()
        .get_transform();
    let obj = agent.new_object()?;
    let val = Value::object(obj);
    with_root(agent, val, |agent| {
        for (name, v) in [
            ("a", m.a),
            ("b", m.b),
            ("c", m.c),
            ("d", m.d),
            ("e", m.e),
            ("f", m.f),
            ("m11", m.a),
            ("m12", m.b),
            ("m21", m.c),
            ("m22", m.d),
            ("m41", m.e),
            ("m42", m.f),
        ] {
            let k = agent.heap.key(name)?;
            agent.set(obj, k, Value::number(v), true)?;
        }
        let k = agent.heap.key("is2D")?;
        agent.set(obj, k, Value::TRUE, true)?;
        Ok(val)
    })
}

// ---- Rects & Paths ---------------------------------------------------------

fn ctx_clear_rect(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let (x, y, w, h) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
    );
    ctx.backing
        .canvas
        .borrow_mut()
        .clear_rect(x, y, w, h)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

fn ctx_fill_rect(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let (x, y, w, h) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
    );
    ctx.backing
        .canvas
        .borrow_mut()
        .fill_rect(x, y, w, h)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

fn ctx_stroke_rect(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let (x, y, w, h) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
    );
    ctx.backing
        .canvas
        .borrow_mut()
        .stroke_rect(x, y, w, h)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

fn ctx_begin_path(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    this_ctx(agent, this)?
        .backing
        .canvas
        .borrow_mut()
        .begin_path();
    Ok(Value::UNDEFINED)
}

fn ctx_close_path(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    this_ctx(agent, this)?
        .backing
        .canvas
        .borrow_mut()
        .close_path();
    Ok(Value::UNDEFINED)
}

fn ctx_move_to(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let (x, y) = (num(agent, args, 0)?, num(agent, args, 1)?);
    ctx.backing.canvas.borrow_mut().move_to(x, y);
    Ok(Value::UNDEFINED)
}

fn ctx_line_to(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let (x, y) = (num(agent, args, 0)?, num(agent, args, 1)?);
    ctx.backing.canvas.borrow_mut().line_to(x, y);
    Ok(Value::UNDEFINED)
}

fn ctx_quadratic(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let (cpx, cpy, x, y) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
    );
    ctx.backing
        .canvas
        .borrow_mut()
        .quadratic_curve_to(cpx, cpy, x, y);
    Ok(Value::UNDEFINED)
}

fn ctx_bezier(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let (cp1x, cp1y, cp2x, cp2y, x, y) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
        num(agent, args, 4)?,
        num(agent, args, 5)?,
    );
    ctx.backing
        .canvas
        .borrow_mut()
        .bezier_curve_to(cp1x, cp1y, cp2x, cp2y, x, y);
    Ok(Value::UNDEFINED)
}

fn ctx_arc_to(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let (x1, y1, x2, y2, r) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
        num(agent, args, 4)?,
    );
    ctx.backing
        .canvas
        .borrow_mut()
        .arc_to(x1, y1, x2, y2, r)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

fn ctx_rect(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let (x, y, w, h) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
    );
    ctx.backing.canvas.borrow_mut().rect(x, y, w, h);
    Ok(Value::UNDEFINED)
}

fn ctx_round_rect(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let (x, y, w, h) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
    );
    let radii = parse_radii(agent, args.get(4).copied().unwrap_or(Value::UNDEFINED))?;
    ctx.backing
        .canvas
        .borrow_mut()
        .round_rect(x, y, w, h, &radii)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

fn ctx_arc(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let (x, y, r, start, end) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
        num(agent, args, 4)?,
    );
    let ccw = agent.to_boolean(args.get(5).copied().unwrap_or(Value::UNDEFINED));
    ctx.backing
        .canvas
        .borrow_mut()
        .arc(x, y, r, start, end, ccw)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

fn ctx_ellipse(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let (x, y, rx, ry, rot, start, end) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
        num(agent, args, 4)?,
        num(agent, args, 5)?,
        num(agent, args, 6)?,
    );
    let ccw = agent.to_boolean(args.get(7).copied().unwrap_or(Value::UNDEFINED));
    ctx.backing
        .canvas
        .borrow_mut()
        .ellipse(x, y, rx, ry, rot, start, end, ccw)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

// ---- Fill, stroke, clip, hit-testing ---------------------------------------

fn parse_fill_rule(agent: &mut Agent, val: Value) -> JsResult<FillRule> {
    if val == Value::UNDEFINED {
        return Ok(FillRule::NonZero);
    }
    let s = coerce_string(agent, val)?;
    match agent.heap.string(s).to_text().as_str() {
        "nonzero" => Ok(FillRule::NonZero),
        "evenodd" => Ok(FillRule::EvenOdd),
        _ => agent.type_error("CanvasFillRule must be 'nonzero' or 'evenodd'"),
    }
}

fn ctx_fill(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    if let Some(&arg0) = args.first() {
        if let Some(p) = path2d_state(agent, arg0) {
            let rule = parse_fill_rule(agent, args.get(1).copied().unwrap_or(Value::UNDEFINED))?;
            ctx.backing
                .canvas
                .borrow_mut()
                .fill_path(&p.path.borrow(), rule)
                .map_err(|e| canvas_error_to_abrupt(agent, e))?;
            return Ok(Value::UNDEFINED);
        }
        let rule = parse_fill_rule(agent, arg0)?;
        ctx.backing
            .canvas
            .borrow_mut()
            .fill(rule)
            .map_err(|e| canvas_error_to_abrupt(agent, e))?;
        return Ok(Value::UNDEFINED);
    }
    ctx.backing
        .canvas
        .borrow_mut()
        .fill(FillRule::NonZero)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

fn ctx_stroke(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    if let Some(&arg0) = args.first().filter(|&&v| v != Value::UNDEFINED) {
        let Some(p) = path2d_state(agent, arg0) else {
            return agent.type_error("stroke() argument must be a Path2D");
        };
        ctx.backing
            .canvas
            .borrow_mut()
            .stroke_path(&p.path.borrow())
            .map_err(|e| canvas_error_to_abrupt(agent, e))?;
        return Ok(Value::UNDEFINED);
    }
    ctx.backing
        .canvas
        .borrow_mut()
        .stroke()
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

fn ctx_clip(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    if let Some(&arg0) = args.first() {
        if let Some(p) = path2d_state(agent, arg0) {
            let rule = parse_fill_rule(agent, args.get(1).copied().unwrap_or(Value::UNDEFINED))?;
            ctx.backing
                .canvas
                .borrow_mut()
                .clip_path(&p.path.borrow(), rule)
                .map_err(|e| canvas_error_to_abrupt(agent, e))?;
            return Ok(Value::UNDEFINED);
        }
        let rule = parse_fill_rule(agent, arg0)?;
        ctx.backing
            .canvas
            .borrow_mut()
            .clip(rule)
            .map_err(|e| canvas_error_to_abrupt(agent, e))?;
        return Ok(Value::UNDEFINED);
    }
    ctx.backing
        .canvas
        .borrow_mut()
        .clip(FillRule::NonZero)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

fn ctx_is_point_in_path(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let arg0 = required_arg(agent, args, 0)?;
    if let Some(p) = path2d_state(agent, arg0) {
        let (x, y) = (num(agent, args, 1)?, num(agent, args, 2)?);
        let rule = parse_fill_rule(agent, args.get(3).copied().unwrap_or(Value::UNDEFINED))?;
        let hit = ctx
            .backing
            .canvas
            .borrow()
            .is_point_in_path_with(&p.path.borrow(), x, y, rule);
        return Ok(Value::boolean(hit));
    }
    let (x, y) = (num(agent, args, 0)?, num(agent, args, 1)?);
    let rule = parse_fill_rule(agent, args.get(2).copied().unwrap_or(Value::UNDEFINED))?;
    let hit = ctx.backing.canvas.borrow().is_point_in_path(x, y, rule);
    Ok(Value::boolean(hit))
}

fn ctx_is_point_in_stroke(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let arg0 = required_arg(agent, args, 0)?;
    if let Some(p) = path2d_state(agent, arg0) {
        let (x, y) = (num(agent, args, 1)?, num(agent, args, 2)?);
        let hit = ctx
            .backing
            .canvas
            .borrow()
            .is_point_in_stroke_with(&p.path.borrow(), x, y);
        return Ok(Value::boolean(hit));
    }
    let (x, y) = (num(agent, args, 0)?, num(agent, args, 1)?);
    let hit = ctx.backing.canvas.borrow().is_point_in_stroke(x, y);
    Ok(Value::boolean(hit))
}

// ---- Line dash -------------------------------------------------------------

fn ctx_set_line_dash(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let seq = required_arg(agent, args, 0)?;
    let mut segments = Vec::new();
    agent.iterate_values(seq, |agent, item| {
        segments.push(agent.to_number(item)?);
        Ok(true)
    })?;
    ctx.backing
        .canvas
        .borrow_mut()
        .set_line_dash(&segments)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

fn ctx_get_line_dash(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let vals: Vec<Value> = ctx
        .backing
        .canvas
        .borrow()
        .get_line_dash()
        .iter()
        .map(|&v| Value::number(v))
        .collect();
    let arr = agent.create_array_from_list(&vals)?;
    Ok(Value::object(arr))
}

// ---- Gradients & Patterns --------------------------------------------------

fn ctx_create_linear_gradient(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let _ = this_ctx(agent, this)?;
    let (x0, y0, x1, y1) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
    );
    let g = LinearGradient::new(x0, y0, x1, y1).map_err(|e| canvas_error_to_abrupt(agent, e))?;
    new_gradient(agent, GradientKind::Linear(g))
}

fn ctx_create_radial_gradient(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let _ = this_ctx(agent, this)?;
    let (x0, y0, r0, x1, y1, r1) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
        num(agent, args, 4)?,
        num(agent, args, 5)?,
    );
    let g = RadialGradient::new(x0, y0, r0, x1, y1, r1)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    new_gradient(agent, GradientKind::Radial(g))
}

fn ctx_create_conic_gradient(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let _ = this_ctx(agent, this)?;
    let (angle, x, y) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
    );
    let g = ConicGradient::new(angle, x, y).map_err(|e| canvas_error_to_abrupt(agent, e))?;
    new_gradient(agent, GradientKind::Conic(g))
}

fn ctx_create_pattern(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let _ = this_ctx(agent, this)?;
    let source = required_arg(agent, args, 0)?;
    let repeat = parse_repeat(agent, args.get(1).copied().unwrap_or(Value::UNDEFINED))?;

    if let Some(bm) = image_bitmap_state(agent, source) {
        let guard = bm.data.borrow();
        let Some(data) = guard.as_ref() else {
            let err = dom_exception::new(agent, "InvalidStateError", "ImageBitmap is detached")?;
            return Err(Abrupt::Throw(err));
        };
        let img = data.to_paint_image();
        drop(guard);
        return new_pattern(agent, CanvasPattern::new(img, repeat));
    }
    if let Some(src_backing) = resolve_canvas_source(agent, source)? {
        let img = src_backing
            .canvas
            .borrow()
            .to_paint_image()
            .map_err(|e| canvas_error_to_abrupt(agent, e))?;
        let Some(img) = img else {
            return Ok(Value::NULL);
        };
        return new_pattern(agent, CanvasPattern::new(img, repeat));
    }
    agent.type_error("Unsupported createPattern image source")
}

// ---- Text ------------------------------------------------------------------

fn ctx_fill_text(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let text_val = required_arg(agent, args, 0)?;
    let text_s = coerce_string(agent, text_val)?;
    let text = agent.heap.string(text_s).to_text();
    let (x, y) = (num(agent, args, 1)?, num(agent, args, 2)?);
    let max_width = match args.get(3).copied() {
        None | Some(Value::UNDEFINED) => None,
        Some(v) => Some(agent.to_number(v)?),
    };
    ctx.backing
        .canvas
        .borrow_mut()
        .fill_text(&text, x, y, max_width)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

fn ctx_stroke_text(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let text_val = required_arg(agent, args, 0)?;
    let text_s = coerce_string(agent, text_val)?;
    let text = agent.heap.string(text_s).to_text();
    let (x, y) = (num(agent, args, 1)?, num(agent, args, 2)?);
    let max_width = match args.get(3).copied() {
        None | Some(Value::UNDEFINED) => None,
        Some(v) => Some(agent.to_number(v)?),
    };
    ctx.backing
        .canvas
        .borrow_mut()
        .stroke_text(&text, x, y, max_width)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

fn ctx_measure_text(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let text_val = required_arg(agent, args, 0)?;
    let text_s = coerce_string(agent, text_val)?;
    let text = agent.heap.string(text_s).to_text();
    let metrics = ctx.backing.canvas.borrow().measure_text(&text);
    new_text_metrics(agent, metrics)
}

// ---- drawImage & ImageData -------------------------------------------------

fn ctx_draw_image(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let source = required_arg(agent, args, 0)?;
    if args.len() != 3 && args.len() != 5 && args.len() != 9 {
        return agent.type_error("drawImage requires 3, 5, or 9 arguments");
    }

    // Extract (src_w, src_h) and perform draw
    if let Some(bm) = image_bitmap_state(agent, source) {
        let guard = bm.data.borrow();
        let Some(data) = guard.as_ref() else {
            let err = dom_exception::new(agent, "InvalidStateError", "ImageBitmap is detached")?;
            return Err(Abrupt::Throw(err));
        };
        let (sw0, sh0) = (f64::from(data.width()), f64::from(data.height()));
        let (src, dst) = parse_draw_rects(agent, args, sw0, sh0)?;
        ctx.backing
            .canvas
            .borrow_mut()
            .draw_bitmap(data, src, dst)
            .map_err(|e| canvas_error_to_abrupt(agent, e))?;
        return Ok(Value::UNDEFINED);
    }

    if let Some(src_backing) = resolve_canvas_source(agent, source)? {
        if !src_backing.origin_clean.get() {
            ctx.backing.origin_clean.set(false);
        }
        let (sw0, sh0) = (
            f64::from(src_backing.width()),
            f64::from(src_backing.height()),
        );
        if sw0 == 0.0 || sh0 == 0.0 {
            let err = dom_exception::new(
                agent,
                "InvalidStateError",
                "Cannot drawImage from a zero-sized canvas",
            )?;
            return Err(Abrupt::Throw(err));
        }
        let (src, dst) = parse_draw_rects(agent, args, sw0, sh0)?;
        if Rc::ptr_eq(&ctx.backing, &src_backing) {
            ctx.backing
                .canvas
                .borrow_mut()
                .draw_canvas_self(src, dst)
                .map_err(|e| canvas_error_to_abrupt(agent, e))?;
        } else {
            ctx.backing
                .canvas
                .borrow_mut()
                .draw_canvas(&src_backing.canvas.borrow(), src, dst)
                .map_err(|e| canvas_error_to_abrupt(agent, e))?;
        }
        return Ok(Value::UNDEFINED);
    }

    agent.type_error("Unsupported drawImage source")
}

type Rect = (f64, f64, f64, f64);

fn parse_draw_rects(
    agent: &mut Agent,
    args: &[Value],
    sw0: f64,
    sh0: f64,
) -> JsResult<(Rect, Rect)> {
    if args.len() == 3 {
        let (dx, dy) = (num(agent, args, 1)?, num(agent, args, 2)?);
        Ok(((0.0, 0.0, sw0, sh0), (dx, dy, sw0, sh0)))
    } else if args.len() == 5 {
        let (dx, dy, dw, dh) = (
            num(agent, args, 1)?,
            num(agent, args, 2)?,
            num(agent, args, 3)?,
            num(agent, args, 4)?,
        );
        Ok(((0.0, 0.0, sw0, sh0), (dx, dy, dw, dh)))
    } else {
        let (sx, sy, sw, sh, dx, dy, dw, dh) = (
            num(agent, args, 1)?,
            num(agent, args, 2)?,
            num(agent, args, 3)?,
            num(agent, args, 4)?,
            num(agent, args, 5)?,
            num(agent, args, 6)?,
            num(agent, args, 7)?,
            num(agent, args, 8)?,
        );
        Ok(((sx, sy, sw, sh), (dx, dy, dw, dh)))
    }
}

fn ctx_create_image_data(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let arg0 = required_arg(agent, args, 0)?;
    let (w, h) = if let Some(existing) = image_data_state(agent, arg0) {
        (existing.width, existing.height)
    } else {
        let sw = to_long(agent, arg0, IntegerConversion::Wrap)?.unsigned_abs();
        let arg1 = required_arg(agent, args, 1)?;
        let sh = to_long(agent, arg1, IntegerConversion::Wrap)?.unsigned_abs();
        if sw == 0 || sh == 0 {
            let err = dom_exception::new(
                agent,
                "IndexSizeError",
                "createImageData dimensions must be non-zero",
            )?;
            return Err(Abrupt::Throw(err));
        }
        (sw, sh)
    };
    let img = ctx
        .backing
        .canvas
        .borrow()
        .create_image_data(w, h)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    new_image_data_from_bytes(agent, img.width(), img.height(), img.data())
}

fn ctx_get_image_data(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    if !ctx.backing.origin_clean.get() {
        let err = dom_exception::new(agent, "SecurityError", "The canvas has been tainted")?;
        return Err(Abrupt::Throw(err));
    }
    let a0 = required_arg(agent, args, 0)?;
    let sx = to_long(agent, a0, IntegerConversion::Wrap)?;
    let a1 = required_arg(agent, args, 1)?;
    let sy = to_long(agent, a1, IntegerConversion::Wrap)?;
    let a2 = required_arg(agent, args, 2)?;
    let sw = to_long(agent, a2, IntegerConversion::Wrap)?;
    let a3 = required_arg(agent, args, 3)?;
    let sh = to_long(agent, a3, IntegerConversion::Wrap)?;
    if sw == 0 || sh == 0 {
        let err = dom_exception::new(
            agent,
            "IndexSizeError",
            "getImageData width and height must be non-zero",
        )?;
        return Err(Abrupt::Throw(err));
    }
    let img = ctx
        .backing
        .canvas
        .borrow()
        .get_image_data(sx, sy, sw, sh)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    new_image_data_from_bytes(agent, img.width(), img.height(), img.data())
}

fn ctx_put_image_data(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ctx = this_ctx(agent, this)?;
    let img_val = required_arg(agent, args, 0)?;
    let Some(img_state) = image_data_state(agent, img_val) else {
        return agent.type_error("putImageData first argument must be an ImageData");
    };
    let a1 = required_arg(agent, args, 1)?;
    let dx = to_long(agent, a1, IntegerConversion::Wrap)?;
    let a2 = required_arg(agent, args, 2)?;
    let dy = to_long(agent, a2, IntegerConversion::Wrap)?;
    let dirty = if args.len() >= 7 {
        let dirty_x = to_long(agent, args[3], IntegerConversion::Wrap)?;
        let dirty_y = to_long(agent, args[4], IntegerConversion::Wrap)?;
        let dirty_w = to_long(agent, args[5], IntegerConversion::Wrap)?;
        let dirty_h = to_long(agent, args[6], IntegerConversion::Wrap)?;
        Some((dirty_x, dirty_y, dirty_w, dirty_h))
    } else {
        None
    };
    let bytes = read_image_data_bytes(agent, &img_state)?;
    ctx.backing
        .canvas
        .borrow_mut()
        .put_image_data_bytes(&bytes, img_state.width, img_state.height, dx, dy, dirty)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}
