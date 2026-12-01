//! Canvas 2D bindings (`HTMLCanvasElement`, `CanvasRenderingContext2D`,
//! `Path2D`, `OffscreenCanvas`, `ImageBitmap`, `ImageData`, `CanvasGradient`,
//! `CanvasPattern`, `TextMetrics`, `createImageBitmap`) and page paint
//! compositing integration tests (`graphics.canvas` step 2).

use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;

use rustic_bindings::dom_exception;
use rustic_bindings::page::{self, PageTree};
use rustic_dom::{Document, DocumentLimits, NodeId, QualifiedName};
use rustic_js::runtime::Agent;
use rustic_raster::canvas::{Canvas2d, CanvasLimits};

#[derive(Debug)]
struct Tree(RefCell<Document>);

impl PageTree for Tree {
    fn read(&self) -> Option<Ref<'_, Document>> {
        self.0.try_borrow().ok()
    }

    fn write(&self) -> Option<RefMut<'_, Document>> {
        self.0.try_borrow_mut().ok()
    }
}

fn setup_with_canvas() -> (Agent, NodeId) {
    let mut doc = Document::new(DocumentLimits::default()).unwrap();
    let html = doc
        .create_element(QualifiedName::html("html").unwrap())
        .unwrap();
    let body = doc
        .create_element(QualifiedName::html("body").unwrap())
        .unwrap();
    let canvas = doc
        .create_element(QualifiedName::html("canvas").unwrap())
        .unwrap();
    doc.append_child(doc.root(), html).unwrap();
    doc.append_child(html, body).unwrap();
    doc.append_child(body, canvas).unwrap();
    let mut agent = Agent::new().unwrap();
    dom_exception::install(&mut agent).unwrap();
    page::install(&mut agent, Rc::new(Tree(RefCell::new(doc)))).unwrap();
    (agent, canvas)
}

fn run_async(agent: &mut Agent, script: &str) -> String {
    let wrapped = format!(
        "var checked = 'pending';
         function eq(a, b) {{ if (a !== b) throw new Error(`${{a}} != ${{b}}`); }}
         (async () => {{ {script} }})().then(() => {{ checked = 'pass'; }},
                                           e => {{ checked = (e && e.name ? e.name + ': ' : '') + String(e && e.message ? e.message : e); }});"
    );
    agent.evaluate(&wrapped).unwrap();
    agent.run_jobs().unwrap();
    let value = agent.evaluate("checked").unwrap().as_string().unwrap();
    agent.heap.string(value).to_text()
}

#[test]
fn canvas_2d_drawing_paths_gradients_patterns_text_and_image_data() {
    let (mut agent, _canvas) = setup_with_canvas();
    let result = run_async(
        &mut agent,
        r#"
        const c = document.body.firstChild;
        eq(c instanceof HTMLCanvasElement, true);
        eq(c.width, 300);
        eq(c.height, 150);
        c.width = 40;
        c.height = 40;
        eq(c.width, 40);
        eq(c.height, 40);
        eq(c.getContext('webgl-unknown'), null);

        const ctx = c.getContext('2d');
        eq(ctx instanceof CanvasRenderingContext2D, true);
        eq(c.getContext('2d'), ctx);
        eq(ctx.canvas, c);
        eq(ctx.isContextLost(), false);

        // fillRect + getImageData + clearRect
        ctx.fillStyle = '#ff0000';
        ctx.fillRect(0, 0, 20, 20);
        const px = ctx.getImageData(5, 5, 1, 1);
        eq(px instanceof ImageData, true);
        eq(px.data instanceof Uint8ClampedArray, true);
        eq(px.width, 1);
        eq(px.height, 1);
        eq(px.colorSpace, 'srgb');
        eq(px.data[0], 255);
        eq(px.data[1], 0);
        eq(px.data[2], 0);
        eq(px.data[3], 255);

        ctx.clearRect(4, 4, 2, 2);
        eq(ctx.getImageData(5, 5, 1, 1).data[3], 0);

        // save / restore / transform / getTransform / clip
        ctx.save();
        ctx.translate(10, 10);
        ctx.scale(2, 2);
        const m = ctx.getTransform();
        eq(m.a, 2);
        eq(m.d, 2);
        eq(m.e, 10);
        eq(m.f, 10);
        ctx.restore();
        eq(ctx.getTransform().a, 1);
        eq(ctx.getTransform().e, 0);

        // Path2D + fill + stroke + isPointInPath + isPointInStroke
        const path = new Path2D('M 20 0 L 40 0 L 40 20 L 20 20 Z');
        eq(ctx.isPointInPath(path, 30, 10), true);
        eq(ctx.isPointInPath(path, 5, 5), false);
        ctx.fillStyle = '#00ff00';
        ctx.fill(path);
        const gPx = ctx.getImageData(30, 10, 1, 1).data;
        eq(gPx[0], 0);
        eq(gPx[1], 255);
        eq(gPx[2], 0);

        ctx.lineWidth = 4;
        ctx.lineCap = 'round';
        ctx.lineJoin = 'bevel';
        ctx.setLineDash([4, 2]);
        eq(ctx.getLineDash().join(','), '4,2');
        ctx.lineDashOffset = 1;
        eq(ctx.lineDashOffset, 1);
        ctx.strokeStyle = '#0000ff';
        ctx.stroke(path);
        eq(ctx.isPointInStroke(path, 20, 10), true);

        // Gradients & patterns
        const lg = ctx.createLinearGradient(0, 20, 40, 20);
        lg.addColorStop(0, '#ff0000');
        lg.addColorStop(1, '#0000ff');
        ctx.fillStyle = lg;
        ctx.fillRect(0, 20, 40, 10);
        eq(ctx.getImageData(0, 25, 1, 1).data[0] > 200, true);
        eq(ctx.getImageData(39, 25, 1, 1).data[2] > 200, true);

        const rg = ctx.createRadialGradient(20, 20, 1, 20, 20, 10);
        rg.addColorStop(0, 'white');
        rg.addColorStop(1, 'black');
        const cg = ctx.createConicGradient(0, 20, 20);
        cg.addColorStop(0, 'red');
        cg.addColorStop(1, 'blue');

        const pat = ctx.createPattern(c, 'repeat');
        eq(pat instanceof CanvasPattern, true);
        pat.setTransform({ a: 1, b: 0, c: 0, d: 1, e: 0, f: 0 });

        // Compositing & shadows
        ctx.globalAlpha = 0.5;
        eq(ctx.globalAlpha, 0.5);
        ctx.globalCompositeOperation = 'multiply';
        eq(ctx.globalCompositeOperation, 'multiply');
        ctx.shadowBlur = 2;
        ctx.shadowOffsetX = 1;
        ctx.shadowOffsetY = 1;
        ctx.shadowColor = 'rgba(0, 0, 0, 0.5)';
        ctx.reset();
        eq(ctx.globalAlpha, 1);
        eq(ctx.globalCompositeOperation, 'source-over');

        // Text metrics + fillText / strokeText
        ctx.font = '14px sans-serif';
        ctx.textAlign = 'left';
        ctx.textBaseline = 'alphabetic';
        ctx.direction = 'ltr';
        ctx.letterSpacing = '1px';
        const tm = ctx.measureText('Hi');
        eq(tm instanceof TextMetrics, true);
        eq(tm.width > 0, true);
        eq(typeof tm.fontBoundingBoxAscent, 'number');
        ctx.fillStyle = '#000000';
        ctx.fillText('Hi', 2, 16);
        ctx.strokeText('Hi', 2, 32);

        // createImageData + putImageData
        const id = ctx.createImageData(2, 2);
        id.data[0] = 12; id.data[1] = 34; id.data[2] = 56; id.data[3] = 255;
        ctx.putImageData(id, 0, 0);
        const readBack = ctx.getImageData(0, 0, 1, 1).data;
        eq(readBack[0], 12);
        eq(readBack[1], 34);
        eq(readBack[2], 56);
        eq(readBack[3], 255);

        // toDataURL & toBlob
        const url = c.toDataURL();
        eq(url.startsWith('data:image/png;base64,'), true);
        let blobSize = 0;
        let blobType = '';
        c.toBlob((b) => {
            blobSize = b.size;
            blobType = b.type;
        });
        eq(blobType, 'image/png');
        eq(blobSize > 8, true);
        "#,
    );
    assert_eq!(result, "pass");
}

#[test]
fn offscreen_canvas_image_bitmap_transfer_and_negative_cases() {
    let (mut agent, canvas_node) = setup_with_canvas();
    let result = run_async(
        &mut agent,
        r#"
        // OffscreenCanvas + transferToImageBitmap + convertToBlob
        const oc = new OffscreenCanvas(16, 16);
        eq(oc.width, 16);
        eq(oc.height, 16);
        const octx = oc.getContext('2d');
        eq(octx instanceof OffscreenCanvasRenderingContext2D, true);
        octx.fillStyle = '#112233';
        octx.fillRect(0, 0, 16, 16);
        const blob = await oc.convertToBlob();
        eq(blob.type, 'image/png');
        eq(blob.size > 8, true);

        const bm = oc.transferToImageBitmap();
        eq(bm instanceof ImageBitmap, true);
        eq(bm.width, 16);
        eq(bm.height, 16);

        // Draw ImageBitmap onto another OffscreenCanvas
        const dst = new OffscreenCanvas(16, 16);
        const dctx = dst.getContext('2d');
        dctx.drawImage(bm, 0, 0);
        const px = dctx.getImageData(4, 4, 1, 1).data;
        eq(px[0], 0x11);
        eq(px[1], 0x22);
        eq(px[2], 0x33);
        eq(px[3], 255);

        // createImageBitmap with crop
        const cropped = await createImageBitmap(dst, 2, 2, 8, 8);
        eq(cropped.width, 8);
        eq(cropped.height, 8);

        // structuredClone transfer of ImageBitmap detaches original
        const moved = structuredClone(cropped, { transfer: [cropped] });
        eq(cropped.width, 0);
        eq(cropped.height, 0);
        eq(moved.width, 8);
        eq(moved.height, 8);

        // Negative: drawing a detached/closed ImageBitmap throws InvalidStateError
        moved.close();
        eq(moved.width, 0);
        let detachedErr = '';
        try {
            dctx.drawImage(moved, 0, 0);
        } catch (e) {
            detachedErr = e.name;
        }
        eq(detachedErr, 'InvalidStateError');

        // Negative: transferring already-detached ImageBitmap throws DataCloneError
        let doubleTransferErr = '';
        try {
            structuredClone(moved, { transfer: [moved] });
        } catch (e) {
            doubleTransferErr = e.name;
        }
        eq(doubleTransferErr, 'DataCloneError');

        // Negative: zero-sized ImageData throws IndexSizeError
        let zeroErr = '';
        try {
            new ImageData(0, 10);
        } catch (e) {
            zeroErr = e.name;
        }
        eq(zeroErr, 'IndexSizeError');

        // HTMLCanvasElement.transferControlToOffscreen()
        const c2 = document.createElement('canvas');
        c2.width = 10;
        c2.height = 10;
        const off = c2.transferControlToOffscreen();
        eq(off instanceof OffscreenCanvas, true);
        let secondTransferErr = '';
        try {
            c2.transferControlToOffscreen();
        } catch (e) {
            secondTransferErr = e.name;
        }
        eq(secondTransferErr, 'InvalidStateError');

        let ctxAfterTransferErr = '';
        try {
            c2.getContext('2d');
        } catch (e) {
            ctxAfterTransferErr = e.name;
        }
        eq(ctxAfterTransferErr, 'InvalidStateError');
        "#,
    );
    assert_eq!(result, "pass");

    // Negative: tainted canvas throws SecurityError on toDataURL, toBlob, getImageData
    page::mark_canvas_tainted(&mut agent, canvas_node).unwrap();
    let tainted_res = run_async(
        &mut agent,
        r#"
        const c = document.body.firstChild;
        const ctx = c.getContext('2d');
        let e1 = '', e2 = '', e3 = '';
        try { c.toDataURL(); } catch (e) { e1 = e.name; }
        try { c.toBlob(() => {}); } catch (e) { e2 = e.name; }
        try { ctx.getImageData(0, 0, 1, 1); } catch (e) { e3 = e.name; }
        eq(e1, 'SecurityError');
        eq(e2, 'SecurityError');
        eq(e3, 'SecurityError');
        "#,
    );
    assert_eq!(tainted_res, "pass");
}

#[test]
fn canvas_backing_store_composites_as_paint_image() {
    let (mut agent, canvas_node) = setup_with_canvas();
    let result = run_async(
        &mut agent,
        r#"
        const c = document.body.firstChild;
        c.width = 16;
        c.height = 16;
        const ctx = c.getContext('2d');
        ctx.fillStyle = '#ff0000';
        ctx.fillRect(0, 0, 8, 16);
        ctx.fillStyle = '#0000ff';
        ctx.fillRect(8, 0, 8, 16);
        "#,
    );
    assert_eq!(result, "pass");

    // Collect canvas images for rustic_paint::PaintResources::images
    let images = page::collect_canvas_images(&mut agent);
    let paint_img = images
        .get(&canvas_node)
        .expect("canvas NodeId present in collected paint images");
    assert_eq!(paint_img.width(), 16);
    assert_eq!(paint_img.height(), 16);
    assert!(page::canvas_paint_image(&mut agent, canvas_node).is_some());

    // Composite the exported rustic_paint::Image onto a target surface
    let mut composite_target = Canvas2d::new(32, 32, CanvasLimits::default()).unwrap();
    composite_target
        .draw_image(paint_img, 4.0, 4.0)
        .expect("compositing canvas paint image succeeds");
    // Left half of canvas at (4+2, 4+2) -> red
    let red = composite_target.pixel(6, 6).unwrap();
    assert_eq!((red.r, red.g, red.b, red.a), (255, 0, 0, 255));
    // Right half of canvas at (4+10, 4+2) -> blue
    let blue = composite_target.pixel(14, 6).unwrap();
    assert_eq!((blue.r, blue.g, blue.b, blue.a), (0, 0, 255, 255));
    // Outside composited rect -> transparent
    let outside = composite_target.pixel(0, 0).unwrap();
    assert_eq!(outside.a, 0);
}
