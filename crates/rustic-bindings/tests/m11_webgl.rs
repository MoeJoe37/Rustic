//! M11 WebGL 1.0 and WebGL 2.0 JS bindings integration tests (`graphics.webgl`).

use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;

use rustic_bindings::dom_exception;
use rustic_bindings::page::{self, PageTree};
use rustic_dom::{Document, DocumentLimits, NodeId, QualifiedName};
use rustic_js::runtime::Agent;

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

fn run_script(agent: &mut Agent, script: &str) -> String {
    let wrapped = format!(
        "var result = 'pending';
         function eq(a, b) {{ if (a !== b) throw new Error(`${{a}} !== ${{b}}`); }}
         try {{
             {script}
             result = 'pass';
         }} catch (e) {{
             result = (e && e.name ? e.name + ': ' : '') + String(e && e.message ? e.message : e);
         }}
         result"
    );
    let val = agent.evaluate(&wrapped).unwrap();
    let s = val.as_string().unwrap();
    agent.heap.string(s).to_text()
}

#[test]
fn webgl1_context_shaders_draw_and_read_pixels() {
    let (mut agent, _canvas) = setup_with_canvas();
    let res = run_script(
        &mut agent,
        r#"
        const c = document.body.firstChild;
        c.width = 16;
        c.height = 16;
        const gl = c.getContext('webgl');
        eq(gl instanceof WebGLRenderingContext, true);
        eq(gl instanceof WebGL2RenderingContext, false);
        eq(c.getContext('experimental-webgl'), gl);
        eq(c.getContext('2d'), null);
        eq(c.getContext('webgl2'), null);
        eq(gl.canvas, c);
        eq(gl.drawingBufferWidth, 16);
        eq(gl.drawingBufferHeight, 16);
        eq(gl.isContextLost(), false);
        eq(typeof gl.getParameter(gl.VERSION), 'string');
        eq(gl.getParameter(gl.MAX_VERTEX_ATTRIBS) >= 8, true);

        const vs = gl.createShader(gl.VERTEX_SHADER);
        gl.shaderSource(vs, `
            attribute vec2 a_position;
            void main() {
                gl_Position = vec4(a_position, 0.0, 1.0);
            }
        `);
        gl.compileShader(vs);
        eq(gl.getShaderParameter(vs, gl.COMPILE_STATUS), true);

        const fs = gl.createShader(gl.FRAGMENT_SHADER);
        gl.shaderSource(fs, `
            precision mediump float;
            uniform vec4 u_color;
            void main() {
                gl_FragColor = u_color;
            }
        `);
        gl.compileShader(fs);
        eq(gl.getShaderParameter(fs, gl.COMPILE_STATUS), true);

        const prog = gl.createProgram();
        gl.attachShader(prog, vs);
        gl.attachShader(prog, fs);
        gl.linkProgram(prog);
        eq(gl.getProgramParameter(prog, gl.LINK_STATUS), true);
        gl.useProgram(prog);

        const loc = gl.getAttribLocation(prog, 'a_position');
        eq(loc, 0);
        const uColor = gl.getUniformLocation(prog, 'u_color');
        eq(uColor !== null, true);
        gl.uniform4f(uColor, 0.0, 1.0, 0.0, 1.0);

        const buf = gl.createBuffer();
        gl.bindBuffer(gl.ARRAY_BUFFER, buf);
        const verts = new Float32Array([-1, -1, 3, -1, -1, 3]);
        gl.bufferData(gl.ARRAY_BUFFER, verts, gl.STATIC_DRAW);
        gl.enableVertexAttribArray(loc);
        gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);

        gl.viewport(0, 0, 16, 16);
        gl.clearColor(0.0, 0.0, 1.0, 1.0);
        gl.clear(gl.COLOR_BUFFER_BIT);
        gl.drawArrays(gl.TRIANGLES, 0, 3);
        eq(gl.getError(), gl.NO_ERROR);

        const px = new Uint8Array(4);
        gl.readPixels(8, 8, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
        eq(px[0], 0);
        eq(px[1], 255);
        eq(px[2], 0);
        eq(px[3], 255);
        "#,
    );
    assert_eq!(res, "pass");
}

#[test]
fn webgl1_rejects_invalid_and_es300_shaders() {
    let (mut agent, _canvas) = setup_with_canvas();
    let res = run_script(
        &mut agent,
        r#"
        const c = document.body.firstChild;
        const gl = c.getContext('webgl');

        const badVs = gl.createShader(gl.VERTEX_SHADER);
        gl.shaderSource(badVs, 'void main() { }');
        gl.compileShader(badVs);
        eq(gl.getShaderParameter(badVs, gl.COMPILE_STATUS), false);
        eq(gl.getShaderInfoLog(badVs).length > 0, true);

        const es300Vs = gl.createShader(gl.VERTEX_SHADER);
        gl.shaderSource(es300Vs, '#version 300 es\nin vec2 p;\nvoid main() { gl_Position = vec4(p, 0.0, 1.0); }');
        gl.compileShader(es300Vs);
        eq(gl.getShaderParameter(es300Vs, gl.COMPILE_STATUS), false);
        eq(gl.getShaderInfoLog(es300Vs).includes('300 es'), true);

        const prog = gl.createProgram();
        gl.attachShader(prog, badVs);
        gl.linkProgram(prog);
        eq(gl.getProgramParameter(prog, gl.LINK_STATUS), false);
        "#,
    );
    assert_eq!(res, "pass");
}

#[test]
fn webgl2_vao_fbo_and_es300_shaders() {
    let (mut agent, _canvas) = setup_with_canvas();
    let res = run_script(
        &mut agent,
        r#"
        const c = document.body.firstChild;
        c.width = 8;
        c.height = 8;
        const gl = c.getContext('webgl2');
        eq(gl instanceof WebGL2RenderingContext, true);
        eq(gl instanceof WebGLRenderingContext, true);

        const vs = gl.createShader(gl.VERTEX_SHADER);
        gl.shaderSource(vs, `#version 300 es
            layout(location = 0) in vec2 a_position;
            void main() {
                gl_Position = vec4(a_position, 0.0, 1.0);
            }
        `);
        gl.compileShader(vs);
        eq(gl.getShaderParameter(vs, gl.COMPILE_STATUS), true);

        const fs = gl.createShader(gl.FRAGMENT_SHADER);
        gl.shaderSource(fs, `#version 300 es
            precision highp float;
            uniform vec4 u_color;
            out vec4 outColor;
            void main() {
                outColor = u_color;
            }
        `);
        gl.compileShader(fs);
        eq(gl.getShaderParameter(fs, gl.COMPILE_STATUS), true);

        const prog = gl.createProgram();
        gl.attachShader(prog, vs);
        gl.attachShader(prog, fs);
        gl.linkProgram(prog);
        eq(gl.getProgramParameter(prog, gl.LINK_STATUS), true);
        gl.useProgram(prog);

        const vao = gl.createVertexArray();
        eq(gl.isVertexArray(vao), true);
        gl.bindVertexArray(vao);

        const vbo = gl.createBuffer();
        gl.bindBuffer(gl.ARRAY_BUFFER, vbo);
        gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
        gl.enableVertexAttribArray(0);
        gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);

        // Render into an offscreen FBO texture.
        const tex = gl.createTexture();
        gl.bindTexture(gl.TEXTURE_2D, tex);
        gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 4, 4, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
        const fbo = gl.createFramebuffer();
        gl.bindFramebuffer(gl.FRAMEBUFFER, fbo);
        gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, tex, 0);
        eq(gl.checkFramebufferStatus(gl.FRAMEBUFFER), gl.FRAMEBUFFER_COMPLETE);

        gl.viewport(0, 0, 4, 4);
        gl.uniform4f(gl.getUniformLocation(prog, 'u_color'), 1.0, 0.0, 1.0, 1.0);
        gl.drawArrays(gl.TRIANGLES, 0, 3);
        eq(gl.getError(), gl.NO_ERROR);

        const px = new Uint8Array(4);
        gl.readPixels(2, 2, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
        eq(px[0], 255);
        eq(px[1], 0);
        eq(px[2], 255);
        eq(px[3], 255);
        "#,
    );
    assert_eq!(res, "pass");
}

#[test]
fn webgl_errors_budget_and_tainting() {
    let (mut agent, canvas) = setup_with_canvas();
    let res = run_script(
        &mut agent,
        r#"
        const c = document.body.firstChild;
        const gl = c.getContext('webgl');
        eq(gl.getError(), gl.NO_ERROR);

        // Invalid enum
        gl.enable(0x9999);
        eq(gl.getError(), gl.INVALID_ENUM);

        // Exceeding buffer byte budget -> OUT_OF_MEMORY
        const buf = gl.createBuffer();
        gl.bindBuffer(gl.ARRAY_BUFFER, buf);
        gl.bufferData(gl.ARRAY_BUFFER, 1024 * 1024 * 1024, gl.STATIC_DRAW);
        eq(gl.getError(), gl.OUT_OF_MEMORY);
        "#,
    );
    assert_eq!(res, "pass");

    // Tainting the canvas causes readPixels to throw SecurityError.
    page::mark_canvas_tainted(&mut agent, canvas).unwrap();
    let tainted_res = run_script(
        &mut agent,
        r#"
        const c = document.body.firstChild;
        const gl = c.getContext('webgl');
        const px = new Uint8Array(4);
        gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
        "#,
    );
    assert!(
        tainted_res.starts_with("SecurityError:"),
        "expected SecurityError, got: {tainted_res}"
    );
}
