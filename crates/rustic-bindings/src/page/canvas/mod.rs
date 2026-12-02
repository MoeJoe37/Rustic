//! HTML Canvas 2D bindings (HTML §4.12.5): `HTMLCanvasElement`,
//! `CanvasRenderingContext2D`, `OffscreenCanvas`,
//! `OffscreenCanvasRenderingContext2D`, `Path2D`, `CanvasGradient`,
//! `CanvasPattern`, `ImageData`, `ImageBitmap`, `TextMetrics`,
//! `createImageBitmap()`, and page paint compositing hooks.

mod context2d;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use rustic_dom::{DomString, Node, NodeId, NodeKind, QualifiedName};
use rustic_js::runtime::{
    Abrupt, Agent, CloneError, HostRecord, JsResult, ObjectId, PropertyDescriptor, Value,
};
use rustic_paint::Image;
use rustic_raster::canvas::{
    Affine2D, Canvas2d, CanvasError, CanvasLimits, CanvasPath, CanvasPattern, ConicGradient,
    CornerRadii, ImageBitmapData, ImageBitmapOptions, ImageOrientation, LinearGradient,
    PatternRepeat, PremultiplyAlpha, RadialGradient, ResizeQuality, TextMetrics, parse_css_color,
};

use super::blob;
use super::events::{define_method, with_root};
use super::{
    element_handle, illegal_constructor, install_interface, prototype, required_arg, with_page,
    with_tree_read, with_tree_write,
};
use crate::dom_exception;
use crate::webidl::{IntegerConversion, coerce_string, to_long, to_unsigned_long};

pub(super) const HTML_CANVAS: &str = "HTMLCanvasElement";
pub(super) const CONTEXT_2D: &str = "CanvasRenderingContext2D";
pub(super) const OFFSCREEN_CANVAS: &str = "OffscreenCanvas";
pub(super) const OFFSCREEN_CONTEXT_2D: &str = "OffscreenCanvasRenderingContext2D";
pub(super) const PATH_2D: &str = "Path2D";
pub(super) const GRADIENT: &str = "CanvasGradient";
pub(super) const PATTERN: &str = "CanvasPattern";
pub(super) const IMAGE_DATA: &str = "ImageData";
pub(super) const IMAGE_BITMAP: &str = "ImageBitmap";
pub(super) const TEXT_METRICS: &str = "TextMetrics";

const DEFAULT_WIDTH: u32 = 300;
const DEFAULT_HEIGHT: u32 = 150;
const MAX_PNG_BYTES: usize = 64 * 1024 * 1024;

/// Shared backing store for an `HTMLCanvasElement` or `OffscreenCanvas`.
pub(super) struct CanvasBacking {
    pub(super) canvas: RefCell<Canvas2d>,
    pub(super) origin_clean: Cell<bool>,
}

impl CanvasBacking {
    fn new(width: u32, height: u32) -> Result<Self, CanvasError> {
        Ok(Self {
            canvas: RefCell::new(Canvas2d::new(width, height, CanvasLimits::default())?),
            origin_clean: Cell::new(true),
        })
    }

    pub(super) fn width(&self) -> u32 {
        self.canvas.borrow().width()
    }

    pub(super) fn height(&self) -> u32 {
        self.canvas.borrow().height()
    }

    pub(super) fn resize(&self, width: u32, height: u32) -> Result<(), CanvasError> {
        self.canvas.borrow_mut().resize(width, height)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CanvasContextKind {
    TwoD,
    WebGl1,
    WebGl2,
}

struct ElementCanvasSlot {
    backing: Rc<CanvasBacking>,
    transferred: bool,
    has_context: bool,
    context_kind: Option<CanvasContextKind>,
    webgl: Option<Rc<RefCell<rustic_raster::webgl::WebGlContext>>>,
}

/// Page-level registry mapping `<canvas>` DOM `NodeId`s to their backing stores
/// and cached 2D / WebGL context objects.
#[derive(Debug)]
pub(super) struct CanvasRegistry {
    slots: RefCell<HashMap<NodeId, ElementCanvasSlot>>,
    contexts: ObjectId,
}

impl std::fmt::Debug for ElementCanvasSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ElementCanvasSlot")
            .field("transferred", &self.transferred)
            .field("has_context", &self.has_context)
            .field("context_kind", &self.context_kind)
            .finish()
    }
}

impl CanvasRegistry {
    pub(super) fn new(agent: &mut Agent) -> JsResult<Self> {
        let contexts = agent.new_weak_map()?;
        agent.root(Value::object(contexts))?;
        Ok(Self {
            slots: RefCell::default(),
            contexts,
        })
    }
}

/// Export a single `<canvas>` element's current backing store as a
/// `rustic_paint::Image` for page display-list compositing.
pub(super) fn canvas_paint_image(agent: &mut Agent, node: NodeId) -> Option<Arc<Image>> {
    with_page(agent, |_, page| {
        let slots = page.canvases.slots.borrow();
        let Some(slot) = slots.get(&node) else {
            return Ok(None);
        };
        Ok(slot.backing.canvas.borrow().to_paint_image().ok().flatten())
    })
    .ok()
    .flatten()
}

/// Collect all active `<canvas>` backing stores in this page as
/// `NodeId -> Arc<rustic_paint::Image>` for `rustic_paint::PaintResources.images`.
pub(super) fn collect_canvas_images(agent: &mut Agent) -> HashMap<NodeId, Arc<Image>> {
    with_page(agent, |_, page| {
        let slots = page.canvases.slots.borrow();
        let mut out = HashMap::with_capacity(slots.len());
        for (&node, slot) in slots.iter() {
            if let Ok(Some(img)) = slot.backing.canvas.borrow().to_paint_image() {
                out.insert(node, img);
            }
        }
        Ok(out)
    })
    .unwrap_or_default()
}

/// Host/test hook: mark a `<canvas>` element as origin-dirty (tainted) so
/// `toDataURL`, `toBlob`, and `getImageData` throw `SecurityError`.
pub(super) fn mark_canvas_tainted(agent: &mut Agent, node: NodeId) -> JsResult<()> {
    let backing = ensure_element_backing(agent, node)?;
    backing.origin_clean.set(false);
    with_page(agent, |_, page| {
        if let Some(slot) = page.canvases.slots.borrow().get(&node) {
            if let Some(gl) = &slot.webgl {
                gl.borrow_mut().mark_tainted();
            }
        }
        Ok(())
    })?;
    Ok(())
}

// ---- Host state types ------------------------------------------------------

pub(super) struct OffscreenCanvasState {
    pub(super) backing: RefCell<Option<Rc<CanvasBacking>>>,
    pub(super) context: Cell<Value>,
}

fn trace_offscreen(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    if let Some(oc) = state.downcast_ref::<OffscreenCanvasState>() {
        visit(oc.context.get());
    }
}

pub(super) struct ImageBitmapState {
    pub(super) data: RefCell<Option<Arc<ImageBitmapData>>>,
}

pub(super) struct ImageDataState {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) data: Value,
}

fn trace_image_data(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    if let Some(id) = state.downcast_ref::<ImageDataState>() {
        visit(id.data);
    }
}

pub(super) struct Path2dState {
    pub(super) path: RefCell<CanvasPath>,
}

pub(super) enum GradientKind {
    Linear(LinearGradient),
    Radial(RadialGradient),
    Conic(ConicGradient),
}

pub(super) struct GradientState {
    pub(super) kind: RefCell<GradientKind>,
}

pub(super) struct PatternState {
    pub(super) pattern: RefCell<CanvasPattern>,
}

struct TextMetricsState(TextMetrics);

// ---- Structured clone / transfer for ImageBitmap ---------------------------

struct ImageBitmapRecord(Arc<ImageBitmapData>);

pub(super) fn transferable(agent: &Agent, object: ObjectId) -> Option<bool> {
    if let Some(bm) = agent.host_state::<ImageBitmapState>(object, IMAGE_BITMAP) {
        return Some(bm.data.borrow().is_none());
    }
    None
}

pub(super) fn transfer(agent: &mut Agent, object: ObjectId) -> Result<HostRecord, CloneError> {
    if let Some(bm) = agent.host_state::<ImageBitmapState>(object, IMAGE_BITMAP) {
        let Some(data) = bm.data.borrow_mut().take() else {
            return Err(CloneError::DataClone("ImageBitmap is detached".into()));
        };
        return Ok(HostRecord {
            interface: IMAGE_BITMAP,
            data: Arc::new(ImageBitmapRecord(data)),
        });
    }
    Err(CloneError::DataClone(
        "not a transferable canvas object".into(),
    ))
}

pub(super) fn receive(agent: &mut Agent, record: &HostRecord) -> Result<Value, CloneError> {
    if let Some(ImageBitmapRecord(data)) = record.data.downcast_ref::<ImageBitmapRecord>() {
        return new_image_bitmap(agent, Arc::clone(data)).map_err(CloneError::Abrupt);
    }
    Err(CloneError::DataClone(format!(
        "{} cannot be received here",
        record.interface
    )))
}

// ---- Installation ----------------------------------------------------------

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    // HTMLCanvasElement
    install_interface(
        agent,
        HTML_CANVAS,
        Some("HTMLElement"),
        crate::page::custom_elements::builtins::constructor(HTML_CANVAS),
        0,
        &[],
        |agent, proto| {
            accessor(agent, proto, "width", canvas_get_width, canvas_set_width)?;
            accessor(agent, proto, "height", canvas_get_height, canvas_set_height)?;
            define_method(agent, proto, "getContext", canvas_get_context, 1)?;
            define_method(agent, proto, "toDataURL", canvas_to_data_url, 0)?;
            define_method(agent, proto, "toBlob", canvas_to_blob, 1)?;
            define_method(
                agent,
                proto,
                "transferControlToOffscreen",
                canvas_transfer_control_to_offscreen,
                0,
            )
        },
    )?;

    // OffscreenCanvas
    install_interface(
        agent,
        OFFSCREEN_CANVAS,
        Some(super::events::TARGET),
        construct_offscreen_canvas,
        2,
        &[],
        |agent, proto| {
            accessor(
                agent,
                proto,
                "width",
                offscreen_get_width,
                offscreen_set_width,
            )?;
            accessor(
                agent,
                proto,
                "height",
                offscreen_get_height,
                offscreen_set_height,
            )?;
            define_method(agent, proto, "getContext", offscreen_get_context, 1)?;
            define_method(
                agent,
                proto,
                "transferToImageBitmap",
                offscreen_transfer_to_image_bitmap,
                0,
            )?;
            define_method(agent, proto, "convertToBlob", offscreen_convert_to_blob, 0)
        },
    )?;

    // ImageBitmap
    install_interface(
        agent,
        IMAGE_BITMAP,
        None,
        illegal_constructor,
        0,
        &[
            ("width", "get width", bitmap_width),
            ("height", "get height", bitmap_height),
        ],
        |agent, proto| define_method(agent, proto, "close", bitmap_close, 0),
    )?;

    // ImageData
    install_interface(
        agent,
        IMAGE_DATA,
        None,
        construct_image_data,
        2,
        &[
            ("width", "get width", image_data_width),
            ("height", "get height", image_data_height),
            ("data", "get data", image_data_data),
            ("colorSpace", "get colorSpace", image_data_color_space),
        ],
        |_, _| Ok(()),
    )?;

    // Path2D
    install_interface(
        agent,
        PATH_2D,
        None,
        construct_path2d,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "addPath", path2d_add_path, 1)?;
            define_method(agent, proto, "closePath", path2d_close_path, 0)?;
            define_method(agent, proto, "moveTo", path2d_move_to, 2)?;
            define_method(agent, proto, "lineTo", path2d_line_to, 2)?;
            define_method(agent, proto, "quadraticCurveTo", path2d_quadratic, 4)?;
            define_method(agent, proto, "bezierCurveTo", path2d_bezier, 6)?;
            define_method(agent, proto, "arcTo", path2d_arc_to, 5)?;
            define_method(agent, proto, "rect", path2d_rect, 4)?;
            define_method(agent, proto, "roundRect", path2d_round_rect, 4)?;
            define_method(agent, proto, "arc", path2d_arc, 5)?;
            define_method(agent, proto, "ellipse", path2d_ellipse, 7)
        },
    )?;

    // CanvasGradient
    install_interface(
        agent,
        GRADIENT,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| define_method(agent, proto, "addColorStop", gradient_add_color_stop, 2),
    )?;

    // CanvasPattern
    install_interface(
        agent,
        PATTERN,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| define_method(agent, proto, "setTransform", pattern_set_transform, 0),
    )?;

    // TextMetrics
    install_interface(
        agent,
        TEXT_METRICS,
        None,
        illegal_constructor,
        0,
        &[
            ("width", "get width", tm_field::<0>),
            (
                "actualBoundingBoxLeft",
                "get actualBoundingBoxLeft",
                tm_field::<1>,
            ),
            (
                "actualBoundingBoxRight",
                "get actualBoundingBoxRight",
                tm_field::<2>,
            ),
            (
                "fontBoundingBoxAscent",
                "get fontBoundingBoxAscent",
                tm_field::<3>,
            ),
            (
                "fontBoundingBoxDescent",
                "get fontBoundingBoxDescent",
                tm_field::<4>,
            ),
            (
                "actualBoundingBoxAscent",
                "get actualBoundingBoxAscent",
                tm_field::<5>,
            ),
            (
                "actualBoundingBoxDescent",
                "get actualBoundingBoxDescent",
                tm_field::<6>,
            ),
            ("emHeightAscent", "get emHeightAscent", tm_field::<7>),
            ("emHeightDescent", "get emHeightDescent", tm_field::<8>),
            ("hangingBaseline", "get hangingBaseline", tm_field::<9>),
            (
                "alphabeticBaseline",
                "get alphabeticBaseline",
                tm_field::<10>,
            ),
            (
                "ideographicBaseline",
                "get ideographicBaseline",
                tm_field::<11>,
            ),
        ],
        |_, _| Ok(()),
    )?;

    // CanvasRenderingContext2D & OffscreenCanvasRenderingContext2D
    context2d::install(agent)?;

    // Global createImageBitmap()
    let global = agent.intrinsics.global;
    define_method(agent, global, "createImageBitmap", create_image_bitmap, 1)
}

pub(super) fn accessor(
    agent: &mut Agent,
    proto: ObjectId,
    name: &str,
    get_fn: rustic_js::runtime::NativeFn,
    set_fn: rustic_js::runtime::NativeFn,
) -> JsResult<()> {
    let get = Value::object(agent.new_native_function(get_fn, &format!("get {name}"), 0)?);
    let set = Value::object(agent.new_native_function(set_fn, &format!("set {name}"), 1)?);
    let key = agent.heap.key(name)?;
    agent.define_property_or_throw(
        proto,
        key,
        PropertyDescriptor::accessor(get, set, true, true),
    )
}

// ---- Canvas error mapping --------------------------------------------------

pub(super) fn range_error<T>(agent: &mut Agent, message: &str) -> JsResult<T> {
    Err(agent.throw(rustic_js::runtime::ErrorKind::RangeError, message))
}

pub(super) fn canvas_error_to_abrupt(agent: &mut Agent, err: CanvasError) -> Abrupt {
    let name = match err {
        CanvasError::InvalidArgument | CanvasError::InvalidImageData => "IndexSizeError",
        CanvasError::SurfaceSize
        | CanvasError::MemoryLimit
        | CanvasError::WorkLimit
        | CanvasError::PointLimit
        | CanvasError::StateStackLimit => "RangeError",
    };
    if name == "RangeError" {
        agent.throw(rustic_js::runtime::ErrorKind::RangeError, &err.to_string())
    } else {
        match dom_exception::new(agent, name, &err.to_string()) {
            Ok(v) => Abrupt::Throw(v),
            Err(abrupt) => abrupt,
        }
    }
}

// ---- Element backing lookup ------------------------------------------------

fn canvas_element_node(agent: &mut Agent, this: Value) -> JsResult<NodeId> {
    let (_, node) = element_handle(agent, this)?;
    let is_canvas = with_tree_read(agent, |doc| {
        Ok(matches!(
            doc.node(node).ok().map(Node::kind),
            Some(NodeKind::Element(el)) if el.name().local().eq_ignore_ascii_case("canvas")
        ))
    })?;
    if !is_canvas {
        return agent.type_error("expected an HTMLCanvasElement");
    }
    Ok(node)
}

fn parse_dim_attr(agent: &mut Agent, node: NodeId, name: &str, default: u32) -> JsResult<u32> {
    with_tree_read(agent, |doc| {
        let Some(NodeKind::Element(el)) = doc.node(node).ok().map(Node::kind) else {
            return Ok(default);
        };
        for attr in el.attributes() {
            if attr.name().namespace().is_none() && attr.name().local().eq_ignore_ascii_case(name) {
                let text = String::from_utf16_lossy(attr.value().as_units());
                let trimmed = text.trim();
                if let Ok(n) = trimmed.parse::<u32>() {
                    return Ok(n);
                }
                return Ok(default);
            }
        }
        Ok(default)
    })
}

fn ensure_element_backing(agent: &mut Agent, node: NodeId) -> JsResult<Rc<CanvasBacking>> {
    let existing = with_page(agent, |_, page| {
        Ok(page
            .canvases
            .slots
            .borrow()
            .get(&node)
            .map(|s| Rc::clone(&s.backing)))
    })?;
    if let Some(b) = existing {
        return Ok(b);
    }
    let w = parse_dim_attr(agent, node, "width", DEFAULT_WIDTH)?;
    let h = parse_dim_attr(agent, node, "height", DEFAULT_HEIGHT)?;
    let backing = Rc::new(CanvasBacking::new(w, h).map_err(|e| canvas_error_to_abrupt(agent, e))?);
    with_page(agent, |_, page| {
        page.canvases.slots.borrow_mut().insert(
            node,
            ElementCanvasSlot {
                backing: Rc::clone(&backing),
                transferred: false,
                has_context: false,
                context_kind: None,
                webgl: None,
            },
        );
        Ok(())
    })?;
    Ok(backing)
}

// ---- HTMLCanvasElement methods ---------------------------------------------

fn canvas_get_width(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = canvas_element_node(agent, this)?;
    let backing = ensure_element_backing(agent, node)?;
    Ok(Value::number(f64::from(backing.width())))
}

fn canvas_set_width(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let node = canvas_element_node(agent, this)?;
    let transferred = with_page(agent, |_, page| {
        Ok(page
            .canvases
            .slots
            .borrow()
            .get(&node)
            .is_some_and(|s| s.transferred))
    })?;
    if transferred {
        let err = dom_exception::new(
            agent,
            "InvalidStateError",
            "Cannot resize a canvas whose control has been transferred to OffscreenCanvas",
        )?;
        return Err(Abrupt::Throw(err));
    }
    let w = to_unsigned_long(
        agent,
        args.first().copied().unwrap_or(Value::UNDEFINED),
        IntegerConversion::Wrap,
    )?;
    let backing = ensure_element_backing(agent, node)?;
    let h = backing.height();
    backing
        .resize(w, h)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    with_page(agent, |_, page| {
        if let Some(slot) = page.canvases.slots.borrow().get(&node) {
            if let Some(gl) = &slot.webgl {
                let _ = gl.borrow_mut().resize(w, h);
            }
        }
        Ok(())
    })?;
    with_tree_write(agent, |doc| {
        if let Ok(qn) = QualifiedName::from_parsed(None, None, "width") {
            let _ = doc.set_attribute(node, qn, DomString::from(w.to_string().as_str()));
        }
        Ok(())
    })?;
    Ok(Value::UNDEFINED)
}

fn canvas_get_height(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = canvas_element_node(agent, this)?;
    let backing = ensure_element_backing(agent, node)?;
    Ok(Value::number(f64::from(backing.height())))
}

fn canvas_set_height(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let node = canvas_element_node(agent, this)?;
    let transferred = with_page(agent, |_, page| {
        Ok(page
            .canvases
            .slots
            .borrow()
            .get(&node)
            .is_some_and(|s| s.transferred))
    })?;
    if transferred {
        let err = dom_exception::new(
            agent,
            "InvalidStateError",
            "Cannot resize a canvas whose control has been transferred to OffscreenCanvas",
        )?;
        return Err(Abrupt::Throw(err));
    }
    let h = to_unsigned_long(
        agent,
        args.first().copied().unwrap_or(Value::UNDEFINED),
        IntegerConversion::Wrap,
    )?;
    let backing = ensure_element_backing(agent, node)?;
    let w = backing.width();
    backing
        .resize(w, h)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    with_page(agent, |_, page| {
        if let Some(slot) = page.canvases.slots.borrow().get(&node) {
            if let Some(gl) = &slot.webgl {
                let _ = gl.borrow_mut().resize(w, h);
            }
        }
        Ok(())
    })?;
    with_tree_write(agent, |doc| {
        if let Ok(qn) = QualifiedName::from_parsed(None, None, "height") {
            let _ = doc.set_attribute(node, qn, DomString::from(h.to_string().as_str()));
        }
        Ok(())
    })?;
    Ok(Value::UNDEFINED)
}

fn canvas_get_context(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let node = canvas_element_node(agent, this)?;
    let id_val = required_arg(agent, args, 0)?;
    let id_str = coerce_string(agent, id_val)?;
    let id_text = agent.heap.string(id_str).to_text();
    let requested = match id_text.as_str() {
        "2d" => CanvasContextKind::TwoD,
        "webgl" | "experimental-webgl" => CanvasContextKind::WebGl1,
        "webgl2" => CanvasContextKind::WebGl2,
        _ => return Ok(Value::NULL),
    };
    let (transferred, existing_kind) = with_page(agent, |_, page| {
        let slots = page.canvases.slots.borrow();
        let slot = slots.get(&node);
        Ok((
            slot.is_some_and(|s| s.transferred),
            slot.and_then(|s| s.context_kind),
        ))
    })?;
    if transferred {
        let err = dom_exception::new(
            agent,
            "InvalidStateError",
            "Cannot getContext on a canvas transferred to OffscreenCanvas",
        )?;
        return Err(Abrupt::Throw(err));
    }
    if let Some(kind) = existing_kind {
        if kind != requested {
            return Ok(Value::NULL);
        }
        let cached = with_page(agent, |agent, page| {
            Ok(agent.weak_map_get(page.canvases.contexts, this))
        })?;
        if cached != Value::UNDEFINED {
            return Ok(cached);
        }
    }
    let backing = ensure_element_backing(agent, node)?;
    let (ctx, gl_ref) = match requested {
        CanvasContextKind::TwoD => (
            context2d::new_context(agent, CONTEXT_2D, this, backing)?,
            None,
        ),
        CanvasContextKind::WebGl1 => {
            let (val, gl) = super::webgl::new_context(
                agent,
                rustic_raster::webgl::WebGlVersion::WebGl1,
                this,
                backing.width(),
                backing.height(),
            )?;
            if !backing.origin_clean.get() {
                gl.borrow_mut().mark_tainted();
            }
            (val, Some(gl))
        }
        CanvasContextKind::WebGl2 => {
            let (val, gl) = super::webgl::new_context(
                agent,
                rustic_raster::webgl::WebGlVersion::WebGl2,
                this,
                backing.width(),
                backing.height(),
            )?;
            if !backing.origin_clean.get() {
                gl.borrow_mut().mark_tainted();
            }
            (val, Some(gl))
        }
    };
    with_page(agent, |agent, page| {
        if let Some(slot) = page.canvases.slots.borrow_mut().get_mut(&node) {
            slot.has_context = true;
            slot.context_kind = Some(requested);
            slot.webgl = gl_ref;
        }
        agent.weak_map_set(page.canvases.contexts, this, ctx)?;
        Ok(())
    })?;
    Ok(ctx)
}

fn encode_canvas_png(agent: &mut Agent, backing: &CanvasBacking) -> JsResult<Option<Vec<u8>>> {
    if !backing.origin_clean.get() {
        let err = dom_exception::new(agent, "SecurityError", "The canvas has been tainted")?;
        return Err(Abrupt::Throw(err));
    }
    if let Some(seed) = super::privacy::active_farble_seed(agent)? {
        let w = backing.width();
        let h = backing.height();
        if w == 0 || h == 0 {
            return Ok(None);
        }
        let (Ok(sw), Ok(sh)) = (i32::try_from(w), i32::try_from(h)) else {
            return range_error(agent, "PNG encoding failed: canvas dimensions exceed i32");
        };
        let img = backing
            .canvas
            .borrow()
            .get_image_data(0, 0, sw, sh)
            .map_err(|e| canvas_error_to_abrupt(agent, e))?;
        let mut pixels = img.data().to_vec();
        super::privacy::farble_rgba(&mut pixels, w, h, seed);
        let mut tmp = Canvas2d::new(w, h, CanvasLimits::default())
            .map_err(|e| canvas_error_to_abrupt(agent, e))?;
        tmp.put_image_data_bytes(&pixels, w, h, 0, 0, None)
            .map_err(|e| canvas_error_to_abrupt(agent, e))?;
        return match tmp.encode_png(MAX_PNG_BYTES) {
            None => Ok(None),
            Some(Ok(bytes)) => Ok(Some(bytes)),
            Some(Err(err)) => range_error(agent, &format!("PNG encoding failed: {err}")),
        };
    }
    match backing.canvas.borrow().encode_png(MAX_PNG_BYTES) {
        None => Ok(None),
        Some(Ok(bytes)) => Ok(Some(bytes)),
        Some(Err(err)) => range_error(agent, &format!("PNG encoding failed: {err}")),
    }
}

fn canvas_to_data_url(agent: &mut Agent, this: Value, _args: &[Value]) -> JsResult<Value> {
    let node = canvas_element_node(agent, this)?;
    let backing = ensure_element_backing(agent, node)?;
    match encode_canvas_png(agent, &backing)? {
        None => agent.string("data:,"),
        Some(bytes) => {
            let encoded = base64_encode(&bytes);
            agent.string(&format!("data:image/png;base64,{encoded}"))
        }
    }
}

fn canvas_to_blob(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let node = canvas_element_node(agent, this)?;
    let callback = required_arg(agent, args, 0)?;
    if !agent.is_callable(callback) {
        return agent.type_error("toBlob callback must be a function");
    }
    let backing = ensure_element_backing(agent, node)?;
    let blob_val = match encode_canvas_png(agent, &backing)? {
        None => Value::NULL,
        Some(bytes) => blob::from_bytes(agent, bytes, "image/png".to_owned())?,
    };
    let _ = agent.call(callback, Value::UNDEFINED, &[blob_val])?;
    Ok(Value::UNDEFINED)
}

fn canvas_transfer_control_to_offscreen(
    agent: &mut Agent,
    this: Value,
    _: &[Value],
) -> JsResult<Value> {
    let node = canvas_element_node(agent, this)?;
    let backing = ensure_element_backing(agent, node)?;
    let already = with_page(agent, |_, page| {
        let mut slots = page.canvases.slots.borrow_mut();
        let slot = slots.get_mut(&node).expect("ensured canvas slot");
        if slot.transferred || slot.has_context {
            return Ok(true);
        }
        slot.transferred = true;
        Ok(false)
    })?;
    if already {
        let err = dom_exception::new(
            agent,
            "InvalidStateError",
            "Cannot transferControlToOffscreen after context creation or previous transfer",
        )?;
        return Err(Abrupt::Throw(err));
    }
    let proto = prototype(agent, OFFSCREEN_CANVAS)?;
    let obj = agent.new_traced_host_state(
        OFFSCREEN_CANVAS,
        proto,
        OffscreenCanvasState {
            backing: RefCell::new(Some(backing)),
            context: Cell::new(Value::UNDEFINED),
        },
        0,
        Some(trace_offscreen),
    )?;
    let val = Value::object(obj);
    with_root(agent, val, |agent| {
        super::events::register_target(agent, val)?;
        Ok(val)
    })
}

// ---- OffscreenCanvas -------------------------------------------------------

fn offscreen_state(agent: &Agent, value: Value) -> Option<Rc<OffscreenCanvasState>> {
    agent.host_state(value.as_object()?, OFFSCREEN_CANVAS)
}

fn this_offscreen(agent: &mut Agent, value: Value) -> JsResult<Rc<OffscreenCanvasState>> {
    match offscreen_state(agent, value) {
        Some(s) => Ok(s),
        None => agent.type_error("expected an OffscreenCanvas"),
    }
}

fn construct_offscreen_canvas(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("OffscreenCanvas requires new");
    };
    let w_val = required_arg(agent, args, 0)?;
    let h_val = required_arg(agent, args, 1)?;
    let w = to_unsigned_long(agent, w_val, IntegerConversion::Wrap)?;
    let h = to_unsigned_long(agent, h_val, IntegerConversion::Wrap)?;
    let backing = Rc::new(CanvasBacking::new(w, h).map_err(|e| canvas_error_to_abrupt(agent, e))?);
    let proto = agent.host_prototype_from_new_target(OFFSCREEN_CANVAS, new_target)?;
    let obj = agent.new_traced_host_state(
        OFFSCREEN_CANVAS,
        proto,
        OffscreenCanvasState {
            backing: RefCell::new(Some(backing)),
            context: Cell::new(Value::UNDEFINED),
        },
        0,
        Some(trace_offscreen),
    )?;
    let val = Value::object(obj);
    with_root(agent, val, |agent| {
        super::events::register_target(agent, val)?;
        Ok(val)
    })
}

fn offscreen_backing(agent: &mut Agent, oc: &OffscreenCanvasState) -> JsResult<Rc<CanvasBacking>> {
    match oc.backing.borrow().as_ref() {
        Some(b) => Ok(Rc::clone(b)),
        None => {
            let err = dom_exception::new(
                agent,
                "InvalidStateError",
                "OffscreenCanvas has been detached",
            )?;
            Err(Abrupt::Throw(err))
        }
    }
}

fn offscreen_get_width(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let oc = this_offscreen(agent, this)?;
    let b = offscreen_backing(agent, &oc)?;
    Ok(Value::number(f64::from(b.width())))
}

fn offscreen_set_width(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let oc = this_offscreen(agent, this)?;
    let b = offscreen_backing(agent, &oc)?;
    let w = to_unsigned_long(
        agent,
        args.first().copied().unwrap_or(Value::UNDEFINED),
        IntegerConversion::Wrap,
    )?;
    let h = b.height();
    b.resize(w, h)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

fn offscreen_get_height(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let oc = this_offscreen(agent, this)?;
    let b = offscreen_backing(agent, &oc)?;
    Ok(Value::number(f64::from(b.height())))
}

fn offscreen_set_height(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let oc = this_offscreen(agent, this)?;
    let b = offscreen_backing(agent, &oc)?;
    let h = to_unsigned_long(
        agent,
        args.first().copied().unwrap_or(Value::UNDEFINED),
        IntegerConversion::Wrap,
    )?;
    let w = b.width();
    b.resize(w, h)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

fn offscreen_get_context(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let oc = this_offscreen(agent, this)?;
    let id_val = required_arg(agent, args, 0)?;
    let id_str = coerce_string(agent, id_val)?;
    if agent.heap.string(id_str).to_text() != "2d" {
        return Ok(Value::NULL);
    }
    if oc.context.get() != Value::UNDEFINED {
        return Ok(oc.context.get());
    }
    let b = offscreen_backing(agent, &oc)?;
    let ctx = context2d::new_context(agent, OFFSCREEN_CONTEXT_2D, this, b)?;
    oc.context.set(ctx);
    Ok(ctx)
}

fn offscreen_transfer_to_image_bitmap(
    agent: &mut Agent,
    this: Value,
    _: &[Value],
) -> JsResult<Value> {
    let oc = this_offscreen(agent, this)?;
    let b = offscreen_backing(agent, &oc)?;
    let mut canvas = b.canvas.borrow_mut();
    let Some(surface) = canvas.surface() else {
        let err = dom_exception::new(
            agent,
            "InvalidStateError",
            "Cannot transferToImageBitmap from a zero-sized OffscreenCanvas",
        )?;
        return Err(Abrupt::Throw(err));
    };
    let bitmap = ImageBitmapData::from_surface(
        surface,
        ImageBitmapOptions::default(),
        CanvasLimits::default().raster,
    )
    .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    canvas.clear();
    drop(canvas);
    new_image_bitmap(agent, Arc::new(bitmap))
}

fn offscreen_convert_to_blob(agent: &mut Agent, this: Value, _args: &[Value]) -> JsResult<Value> {
    let oc = this_offscreen(agent, this)?;
    let b = match offscreen_backing(agent, &oc) {
        Ok(b) => b,
        Err(Abrupt::Throw(e)) => return agent.promise_rejected_with(e).map(Value::object),
        Err(other) => return Err(other),
    };
    match encode_canvas_png(agent, &b) {
        Ok(Some(bytes)) => {
            let blob_val = blob::from_bytes(agent, bytes, "image/png".to_owned())?;
            agent.promise_resolved_with(blob_val).map(Value::object)
        }
        Ok(None) => {
            let err = dom_exception::new(
                agent,
                "IndexSizeError",
                "Cannot convert a zero-sized OffscreenCanvas to Blob",
            )?;
            agent.promise_rejected_with(err).map(Value::object)
        }
        Err(Abrupt::Throw(e)) => agent.promise_rejected_with(e).map(Value::object),
        Err(other) => Err(other),
    }
}

// ---- ImageBitmap & createImageBitmap ---------------------------------------

pub(super) fn new_image_bitmap(agent: &mut Agent, data: Arc<ImageBitmapData>) -> JsResult<Value> {
    let proto = prototype(agent, IMAGE_BITMAP)?;
    let obj = agent.new_traced_host_state(
        IMAGE_BITMAP,
        proto,
        ImageBitmapState {
            data: RefCell::new(Some(data)),
        },
        0,
        None,
    )?;
    Ok(Value::object(obj))
}

pub(super) fn image_bitmap_state(agent: &Agent, value: Value) -> Option<Rc<ImageBitmapState>> {
    agent.host_state(value.as_object()?, IMAGE_BITMAP)
}

fn this_bitmap(agent: &mut Agent, value: Value) -> JsResult<Rc<ImageBitmapState>> {
    match image_bitmap_state(agent, value) {
        Some(b) => Ok(b),
        None => agent.type_error("expected an ImageBitmap"),
    }
}

fn bitmap_width(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let bm = this_bitmap(agent, this)?;
    let w = bm.data.borrow().as_ref().map_or(0, |d| d.width());
    Ok(Value::number(f64::from(w)))
}

fn bitmap_height(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let bm = this_bitmap(agent, this)?;
    let h = bm.data.borrow().as_ref().map_or(0, |d| d.height());
    Ok(Value::number(f64::from(h)))
}

fn bitmap_close(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let bm = this_bitmap(agent, this)?;
    bm.data.borrow_mut().take();
    Ok(Value::UNDEFINED)
}

fn parse_bitmap_options(agent: &mut Agent, value: Value) -> JsResult<ImageBitmapOptions> {
    let mut opts = ImageBitmapOptions::default();
    let Some(obj) = value.as_object() else {
        return Ok(opts);
    };
    let k = agent.heap.key("imageOrientation")?;
    let v = agent.get(obj, k)?;
    if v != Value::UNDEFINED {
        let s = coerce_string(agent, v)?;
        match agent.heap.string(s).to_text().as_str() {
            "from-image" | "none" => opts.orientation = ImageOrientation::FromImage,
            "flipY" => opts.orientation = ImageOrientation::FlipY,
            _ => return agent.type_error("invalid imageOrientation"),
        }
    }
    let k = agent.heap.key("premultiplyAlpha")?;
    let v = agent.get(obj, k)?;
    if v != Value::UNDEFINED {
        let s = coerce_string(agent, v)?;
        match agent.heap.string(s).to_text().as_str() {
            "none" => opts.premultiply_alpha = PremultiplyAlpha::None,
            "premultiply" => opts.premultiply_alpha = PremultiplyAlpha::Premultiply,
            "default" => opts.premultiply_alpha = PremultiplyAlpha::Default,
            _ => return agent.type_error("invalid premultiplyAlpha"),
        }
    }
    let k = agent.heap.key("resizeWidth")?;
    let v = agent.get(obj, k)?;
    if v != Value::UNDEFINED {
        opts.resize_width = Some(to_unsigned_long(agent, v, IntegerConversion::Wrap)?);
    }
    let k = agent.heap.key("resizeHeight")?;
    let v = agent.get(obj, k)?;
    if v != Value::UNDEFINED {
        opts.resize_height = Some(to_unsigned_long(agent, v, IntegerConversion::Wrap)?);
    }
    let k = agent.heap.key("resizeQuality")?;
    let v = agent.get(obj, k)?;
    if v != Value::UNDEFINED {
        let s = coerce_string(agent, v)?;
        match ResizeQuality::from_name(&agent.heap.string(s).to_text()) {
            Some(q) => opts.resize_quality = q,
            None => return agent.type_error("invalid resizeQuality"),
        }
    }
    Ok(opts)
}

fn create_image_bitmap(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let result = create_image_bitmap_inner(agent, args);
    match result {
        Ok(bm) => agent.promise_resolved_with(bm).map(Value::object),
        Err(Abrupt::Throw(err)) => agent.promise_rejected_with(err).map(Value::object),
        Err(other) => Err(other),
    }
}

fn create_image_bitmap_inner(agent: &mut Agent, args: &[Value]) -> JsResult<Value> {
    let source = required_arg(agent, args, 0)?;
    let mut opts = if args.len() >= 5 {
        let sx = to_long(agent, args[1], IntegerConversion::Wrap)?;
        let sy = to_long(agent, args[2], IntegerConversion::Wrap)?;
        let sw = to_long(agent, args[3], IntegerConversion::Wrap)?;
        let sh = to_long(agent, args[4], IntegerConversion::Wrap)?;
        if sw == 0 || sh == 0 {
            return range_error(
                agent,
                "createImageBitmap crop width and height must be non-zero",
            );
        }
        let mut o = parse_bitmap_options(agent, args.get(5).copied().unwrap_or(Value::UNDEFINED))?;
        o.crop = Some((sx, sy, sw, sh));
        o
    } else {
        parse_bitmap_options(agent, args.get(1).copied().unwrap_or(Value::UNDEFINED))?
    };
    let _ = &mut opts;
    let limits = CanvasLimits::default().raster;

    // 1. ImageBitmap source
    if let Some(bm) = image_bitmap_state(agent, source) {
        let guard = bm.data.borrow();
        let Some(data) = guard.as_ref() else {
            let err =
                dom_exception::new(agent, "InvalidStateError", "Source ImageBitmap is detached")?;
            return Err(Abrupt::Throw(err));
        };
        let img = data.to_paint_image();
        drop(guard);
        let out = ImageBitmapData::from_image(&img, opts, limits)
            .map_err(|e| canvas_error_to_abrupt(agent, e))?;
        return new_image_bitmap(agent, Arc::new(out));
    }

    // 2. ImageData source
    if let Some(id_state) = image_data_state(agent, source) {
        let bytes = read_image_data_bytes(agent, &id_state)?;
        let out = ImageBitmapData::from_straight_rgba(
            id_state.width,
            id_state.height,
            &bytes,
            opts,
            limits,
        )
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
        return new_image_bitmap(agent, Arc::new(out));
    }

    // 3. OffscreenCanvas source
    if let Some(oc) = offscreen_state(agent, source) {
        let b = offscreen_backing(agent, &oc)?;
        let canvas = b.canvas.borrow();
        let Some(surface) = canvas.surface() else {
            let err = dom_exception::new(
                agent,
                "InvalidStateError",
                "Source OffscreenCanvas has zero dimension",
            )?;
            return Err(Abrupt::Throw(err));
        };
        let out = ImageBitmapData::from_surface(surface, opts, limits)
            .map_err(|e| canvas_error_to_abrupt(agent, e))?;
        return new_image_bitmap(agent, Arc::new(out));
    }

    // 4. HTMLCanvasElement source
    if let Ok(node) = canvas_element_node(agent, source) {
        let b = ensure_element_backing(agent, node)?;
        let canvas = b.canvas.borrow();
        let Some(surface) = canvas.surface() else {
            let err = dom_exception::new(
                agent,
                "InvalidStateError",
                "Source HTMLCanvasElement has zero dimension",
            )?;
            return Err(Abrupt::Throw(err));
        };
        let out = ImageBitmapData::from_surface(surface, opts, limits)
            .map_err(|e| canvas_error_to_abrupt(agent, e))?;
        return new_image_bitmap(agent, Arc::new(out));
    }

    agent.type_error("Unsupported createImageBitmap source")
}

// ---- ImageData -------------------------------------------------------------

pub(super) fn image_data_state(agent: &Agent, value: Value) -> Option<Rc<ImageDataState>> {
    agent.host_state(value.as_object()?, IMAGE_DATA)
}

pub(super) fn read_image_data_bytes(
    agent: &mut Agent,
    state: &ImageDataState,
) -> JsResult<Vec<u8>> {
    let source = agent.web_buffer_source(state.data)?;
    Ok(agent.web_buffer_bytes(source).to_vec())
}

pub(super) fn new_uint8_clamped_array(agent: &mut Agent, bytes: &[u8]) -> JsResult<Value> {
    let owner = agent.intrinsics.global;
    let u8_arr = agent.new_web_uint8_array(owner, bytes)?;
    with_root(agent, u8_arr, |agent| {
        let buf_key = agent.heap.key("buffer")?;
        let buffer = agent.get(u8_arr.as_object().expect("Uint8Array"), buf_key)?;
        let ctor_key = agent.heap.key("Uint8ClampedArray")?;
        let ctor = agent.get(agent.intrinsics.global, ctor_key)?;
        agent.construct(ctor, &[buffer])
    })
}

pub(super) fn new_image_data_from_bytes(
    agent: &mut Agent,
    width: u32,
    height: u32,
    bytes: &[u8],
) -> JsResult<Value> {
    let data = if let Some(seed) = super::privacy::active_farble_seed(agent)? {
        let mut farbled = bytes.to_vec();
        super::privacy::farble_rgba(&mut farbled, width, height, seed);
        new_uint8_clamped_array(agent, &farbled)?
    } else {
        new_uint8_clamped_array(agent, bytes)?
    };
    with_root(agent, data, |agent| {
        let proto = prototype(agent, IMAGE_DATA)?;
        let obj = agent.new_traced_host_state(
            IMAGE_DATA,
            proto,
            ImageDataState {
                width,
                height,
                data,
            },
            0,
            Some(trace_image_data),
        )?;
        Ok(Value::object(obj))
    })
}

fn construct_image_data(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("ImageData requires new");
    };
    let first = required_arg(agent, args, 0)?;
    let second = required_arg(agent, args, 1)?;
    let (width, height, data) = if first.as_object().is_some() {
        let src = agent.web_buffer_source(first)?;
        let byte_len = agent.web_buffer_bytes(src).len();
        if byte_len == 0 || byte_len % 4 != 0 {
            let err = dom_exception::new(
                agent,
                "InvalidStateError",
                "ImageData buffer byte length must be a positive multiple of 4",
            )?;
            return Err(Abrupt::Throw(err));
        }
        let sw = to_unsigned_long(agent, second, IntegerConversion::Wrap)?;
        if sw == 0 {
            let err = dom_exception::new(agent, "IndexSizeError", "ImageData width must be > 0")?;
            return Err(Abrupt::Throw(err));
        }
        let row_bytes = (sw as usize).checked_mul(4).unwrap_or(0);
        if row_bytes == 0 || byte_len % row_bytes != 0 {
            let err = dom_exception::new(
                agent,
                "IndexSizeError",
                "ImageData buffer length does not match width",
            )?;
            return Err(Abrupt::Throw(err));
        }
        let computed_h = (byte_len / row_bytes) as u32;
        let sh = if let Some(&third) = args.get(2).filter(|&&v| v != Value::UNDEFINED) {
            let h = to_unsigned_long(agent, third, IntegerConversion::Wrap)?;
            if h != computed_h {
                let err = dom_exception::new(
                    agent,
                    "IndexSizeError",
                    "ImageData height does not match buffer length",
                )?;
                return Err(Abrupt::Throw(err));
            }
            h
        } else {
            computed_h
        };
        (sw, sh, first)
    } else {
        let sw = to_unsigned_long(agent, first, IntegerConversion::Wrap)?;
        let sh = to_unsigned_long(agent, second, IntegerConversion::Wrap)?;
        if sw == 0 || sh == 0 {
            let err = dom_exception::new(
                agent,
                "IndexSizeError",
                "ImageData dimensions must be non-zero",
            )?;
            return Err(Abrupt::Throw(err));
        }
        let img = rustic_raster::canvas::ImageData::new(sw, sh, CanvasLimits::default().raster)
            .map_err(|e| canvas_error_to_abrupt(agent, e))?;
        let data = new_uint8_clamped_array(agent, img.data())?;
        (sw, sh, data)
    };
    with_root(agent, data, |agent| {
        let proto = agent.host_prototype_from_new_target(IMAGE_DATA, new_target)?;
        let obj = agent.new_traced_host_state(
            IMAGE_DATA,
            proto,
            ImageDataState {
                width,
                height,
                data,
            },
            0,
            Some(trace_image_data),
        )?;
        Ok(Value::object(obj))
    })
}

fn image_data_width(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(s) = image_data_state(agent, this) else {
        return agent.type_error("expected an ImageData");
    };
    Ok(Value::number(f64::from(s.width)))
}

fn image_data_height(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(s) = image_data_state(agent, this) else {
        return agent.type_error("expected an ImageData");
    };
    Ok(Value::number(f64::from(s.height)))
}

fn image_data_data(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(s) = image_data_state(agent, this) else {
        return agent.type_error("expected an ImageData");
    };
    Ok(s.data)
}

fn image_data_color_space(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    if image_data_state(agent, this).is_none() {
        return agent.type_error("expected an ImageData");
    }
    agent.string("srgb")
}

// ---- Path2D ----------------------------------------------------------------

pub(super) fn path2d_state(agent: &Agent, value: Value) -> Option<Rc<Path2dState>> {
    agent.host_state(value.as_object()?, PATH_2D)
}

fn this_path2d(agent: &mut Agent, value: Value) -> JsResult<Rc<Path2dState>> {
    match path2d_state(agent, value) {
        Some(p) => Ok(p),
        None => agent.type_error("expected a Path2D"),
    }
}

fn construct_path2d(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("Path2D requires new");
    };
    let path = match args.first().copied() {
        None | Some(Value::UNDEFINED) => CanvasPath::new(),
        Some(arg0) => {
            if let Some(other) = path2d_state(agent, arg0) {
                other.path.borrow().clone()
            } else {
                let s = coerce_string(agent, arg0)?;
                CanvasPath::from_svg_d(&agent.heap.string(s).to_text())
            }
        }
    };
    let proto = agent.host_prototype_from_new_target(PATH_2D, new_target)?;
    let obj = agent.new_traced_host_state(
        PATH_2D,
        proto,
        Path2dState {
            path: RefCell::new(path),
        },
        0,
        None,
    )?;
    Ok(Value::object(obj))
}

pub(super) fn parse_matrix_2d(agent: &mut Agent, val: Value) -> JsResult<Affine2D> {
    if val.is_nullish() {
        return Ok(Affine2D::IDENTITY);
    }
    let Some(obj) = val.as_object() else {
        return agent.type_error("DOMMatrix2DInit must be an object");
    };
    let mut read = |name: &str, default: f64| -> JsResult<f64> {
        let k = agent.heap.key(name)?;
        let v = agent.get(obj, k)?;
        if v == Value::UNDEFINED {
            Ok(default)
        } else {
            agent.to_number(v)
        }
    };
    let a = read("a", 1.0)?;
    let b = read("b", 0.0)?;
    let c = read("c", 0.0)?;
    let d = read("d", 1.0)?;
    let e = read("e", 0.0)?;
    let f = read("f", 0.0)?;
    Ok(Affine2D { a, b, c, d, e, f })
}

pub(super) fn parse_radii(agent: &mut Agent, val: Value) -> JsResult<Vec<CornerRadii>> {
    if val == Value::UNDEFINED {
        return Ok(vec![CornerRadii::ZERO]);
    }
    if val.as_object().is_some() {
        let mut list = Vec::new();
        agent.iterate_values(val, |agent, item| {
            let r = agent.to_number(item)?;
            if r < 0.0 {
                return range_error(agent, "roundRect radius must not be negative");
            }
            if list.len() < 4 {
                list.push(CornerRadii::uniform(r));
            }
            Ok(true)
        })?;
        return Ok(list);
    }
    let r = agent.to_number(val)?;
    if r < 0.0 {
        return range_error(agent, "roundRect radius must not be negative");
    }
    Ok(vec![CornerRadii::uniform(r)])
}

fn path2d_add_path(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let p = this_path2d(agent, this)?;
    let other_val = required_arg(agent, args, 0)?;
    let other = this_path2d(agent, other_val)?;
    let matrix = parse_matrix_2d(agent, args.get(1).copied().unwrap_or(Value::UNDEFINED))?;
    let snapshot = other.path.borrow().clone();
    p.path.borrow_mut().add_path(&snapshot, matrix);
    Ok(Value::UNDEFINED)
}

fn path2d_close_path(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    this_path2d(agent, this)?.path.borrow_mut().close_path();
    Ok(Value::UNDEFINED)
}

fn num(agent: &mut Agent, args: &[Value], i: usize) -> JsResult<f64> {
    let v = required_arg(agent, args, i)?;
    agent.to_number(v)
}

fn path2d_move_to(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let p = this_path2d(agent, this)?;
    let (x, y) = (num(agent, args, 0)?, num(agent, args, 1)?);
    p.path.borrow_mut().move_to(x, y);
    Ok(Value::UNDEFINED)
}

fn path2d_line_to(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let p = this_path2d(agent, this)?;
    let (x, y) = (num(agent, args, 0)?, num(agent, args, 1)?);
    p.path.borrow_mut().line_to(x, y);
    Ok(Value::UNDEFINED)
}

fn path2d_quadratic(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let p = this_path2d(agent, this)?;
    let (cpx, cpy, x, y) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
    );
    p.path.borrow_mut().quadratic_curve_to(cpx, cpy, x, y);
    Ok(Value::UNDEFINED)
}

fn path2d_bezier(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let p = this_path2d(agent, this)?;
    let (cp1x, cp1y, cp2x, cp2y, x, y) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
        num(agent, args, 4)?,
        num(agent, args, 5)?,
    );
    p.path
        .borrow_mut()
        .bezier_curve_to(cp1x, cp1y, cp2x, cp2y, x, y);
    Ok(Value::UNDEFINED)
}

fn path2d_arc_to(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let p = this_path2d(agent, this)?;
    let (x1, y1, x2, y2, r) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
        num(agent, args, 4)?,
    );
    p.path
        .borrow_mut()
        .arc_to(x1, y1, x2, y2, r)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

fn path2d_rect(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let p = this_path2d(agent, this)?;
    let (x, y, w, h) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
    );
    p.path.borrow_mut().rect(x, y, w, h);
    Ok(Value::UNDEFINED)
}

fn path2d_round_rect(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let p = this_path2d(agent, this)?;
    let (x, y, w, h) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
    );
    let radii = parse_radii(agent, args.get(4).copied().unwrap_or(Value::UNDEFINED))?;
    p.path
        .borrow_mut()
        .round_rect(x, y, w, h, &radii)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

fn path2d_arc(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let p = this_path2d(agent, this)?;
    let (x, y, r, start, end) = (
        num(agent, args, 0)?,
        num(agent, args, 1)?,
        num(agent, args, 2)?,
        num(agent, args, 3)?,
        num(agent, args, 4)?,
    );
    let ccw = agent.to_boolean(args.get(5).copied().unwrap_or(Value::UNDEFINED));
    p.path
        .borrow_mut()
        .arc(x, y, r, start, end, ccw)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

fn path2d_ellipse(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let p = this_path2d(agent, this)?;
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
    p.path
        .borrow_mut()
        .ellipse(x, y, rx, ry, rot, start, end, ccw)
        .map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

// ---- CanvasGradient & CanvasPattern & TextMetrics --------------------------

pub(super) fn new_gradient(agent: &mut Agent, kind: GradientKind) -> JsResult<Value> {
    let proto = prototype(agent, GRADIENT)?;
    let obj = agent.new_traced_host_state(
        GRADIENT,
        proto,
        GradientState {
            kind: RefCell::new(kind),
        },
        0,
        None,
    )?;
    Ok(Value::object(obj))
}

pub(super) fn gradient_state(agent: &Agent, value: Value) -> Option<Rc<GradientState>> {
    agent.host_state(value.as_object()?, GRADIENT)
}

fn gradient_add_color_stop(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(g) = gradient_state(agent, this) else {
        return agent.type_error("expected a CanvasGradient");
    };
    let offset = num(agent, args, 0)?;
    if !offset.is_finite() || !(0.0..=1.0).contains(&offset) {
        let err = dom_exception::new(
            agent,
            "IndexSizeError",
            "Gradient color stop offset must be in [0, 1]",
        )?;
        return Err(Abrupt::Throw(err));
    }
    let color_val = required_arg(agent, args, 1)?;
    let color_s = coerce_string(agent, color_val)?;
    let Some(color) = parse_css_color(&agent.heap.string(color_s).to_text()) else {
        let err = dom_exception::new(agent, "SyntaxError", "Invalid CSS color for addColorStop")?;
        return Err(Abrupt::Throw(err));
    };
    let mut kind = g.kind.borrow_mut();
    let res = match &mut *kind {
        GradientKind::Linear(lg) => lg.add_color_stop(offset as f32, color),
        GradientKind::Radial(rg) => rg.add_color_stop(offset as f32, color),
        GradientKind::Conic(cg) => cg.add_color_stop(offset as f32, color),
    };
    res.map_err(|e| canvas_error_to_abrupt(agent, e))?;
    Ok(Value::UNDEFINED)
}

pub(super) fn new_pattern(agent: &mut Agent, pattern: CanvasPattern) -> JsResult<Value> {
    let proto = prototype(agent, PATTERN)?;
    let obj = agent.new_traced_host_state(
        PATTERN,
        proto,
        PatternState {
            pattern: RefCell::new(pattern),
        },
        0,
        None,
    )?;
    Ok(Value::object(obj))
}

pub(super) fn pattern_state(agent: &Agent, value: Value) -> Option<Rc<PatternState>> {
    agent.host_state(value.as_object()?, PATTERN)
}

fn pattern_set_transform(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(p) = pattern_state(agent, this) else {
        return agent.type_error("expected a CanvasPattern");
    };
    let m = parse_matrix_2d(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    p.pattern.borrow_mut().set_transform(m);
    Ok(Value::UNDEFINED)
}

pub(super) fn new_text_metrics(agent: &mut Agent, metrics: TextMetrics) -> JsResult<Value> {
    let proto = prototype(agent, TEXT_METRICS)?;
    let obj =
        agent.new_traced_host_state(TEXT_METRICS, proto, TextMetricsState(metrics), 0, None)?;
    Ok(Value::object(obj))
}

fn tm_field<const INDEX: usize>(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(tm) = this
        .as_object()
        .and_then(|o| agent.host_state::<TextMetricsState>(o, TEXT_METRICS))
    else {
        return agent.type_error("expected a TextMetrics");
    };
    let m = tm.0;
    let val = match INDEX {
        0 => m.width,
        1 => m.actual_bounding_box_left,
        2 => m.actual_bounding_box_right,
        3 => m.font_bounding_box_ascent,
        4 => m.font_bounding_box_descent,
        5 => m.actual_bounding_box_ascent,
        6 => m.actual_bounding_box_descent,
        7 => m.em_height_ascent,
        8 => m.em_height_descent,
        9 => m.hanging_baseline,
        10 => m.alphabetic_baseline,
        _ => m.ideographic_baseline,
    };
    Ok(Value::number(val))
}

/// Extract a `CanvasBacking` from an `HTMLCanvasElement` or `OffscreenCanvas`.
pub(super) fn resolve_canvas_source(
    agent: &mut Agent,
    value: Value,
) -> JsResult<Option<Rc<CanvasBacking>>> {
    if let Some(oc) = offscreen_state(agent, value) {
        return Ok(Some(offscreen_backing(agent, &oc)?));
    }
    if let Ok(node) = canvas_element_node(agent, value) {
        return Ok(Some(ensure_element_backing(agent, node)?));
    }
    Ok(None)
}

pub(super) fn parse_repeat(agent: &mut Agent, val: Value) -> JsResult<PatternRepeat> {
    if val.is_nullish() {
        return Ok(PatternRepeat::Repeat);
    }
    let s = coerce_string(agent, val)?;
    let text = agent.heap.string(s).to_text();
    let effective = if text.is_empty() {
        "repeat"
    } else {
        text.as_str()
    };
    match PatternRepeat::from_name(effective) {
        Some(r) => Ok(r),
        None => {
            let err = dom_exception::new(
                agent,
                "SyntaxError",
                "Invalid repetition string for createPattern",
            )?;
            Err(Abrupt::Throw(err))
        }
    }
}

// ---- Standard base64 encoder (RFC 4648) for toDataURL ----------------------

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}
