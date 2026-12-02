//! M11 WebGPU (`graphics.webgpu`) JavaScript bindings integration tests.

use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;

use rustic_bindings::dom_exception;
use rustic_bindings::page::{self, PageTree};
use rustic_dom::{Document, DocumentLimits};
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

fn setup() -> Agent {
    let doc = Document::new(DocumentLimits::default()).unwrap();
    let mut agent = Agent::new().unwrap();
    dom_exception::install(&mut agent).unwrap();
    page::install(&mut agent, Rc::new(Tree(RefCell::new(doc)))).unwrap();
    agent
}

fn run_async(agent: &mut Agent, body: &str) -> String {
    let wrapped = format!(
        "var __status = 'pending';
         function eq(a, b) {{
             if (a !== b) throw new Error('expected ' + String(b) + ', got ' + String(a));
         }}
         function ok(cond, msg) {{
             if (!cond) throw new Error(msg || 'assertion failed');
         }}
         (async () => {{
             {body}
         }})().then(
             () => {{ __status = 'pass'; }},
             (e) => {{ __status = (e && e.name ? e.name + ': ' : '') + String(e && e.message ? e.message : e); }}
         );
         __status"
    );
    let _ = agent.evaluate(&wrapped).unwrap();
    agent.run_jobs().unwrap();
    let val = agent.evaluate("__status").unwrap();
    let s = val.as_string().unwrap();
    agent.heap.string(s).to_text()
}

#[test]
fn webgpu_adapter_device_buffers_shaders_and_copy_round_trip() {
    let mut agent = setup();
    let res = run_async(
        &mut agent,
        r#"
        ok(typeof navigator.gpu === 'object', 'navigator.gpu present');
        const fmt = navigator.gpu.getPreferredCanvasFormat();
        ok(fmt === 'bgra8unorm' || fmt === 'rgba8unorm', 'preferred canvas format');

        const adapter = await navigator.gpu.requestAdapter();
        ok(adapter !== null, 'adapter');
        const device = await adapter.requestDevice();
        ok(device !== null, 'device');

        const src = device.createBuffer({
            size: 16,
            usage: GPUBufferUsage.COPY_SRC | GPUBufferUsage.COPY_DST
        });
        const dst = device.createBuffer({
            size: 16,
            usage: GPUBufferUsage.COPY_DST | GPUBufferUsage.MAP_READ
        });
        device.queue.writeBuffer(src, 0, new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]));

        const shader = device.createShaderModule({
            code: '@compute @workgroup_size(4) fn main() {}'
        });
        const pipeline = device.createComputePipeline({
            layout: 'auto',
            compute: { module: shader, entryPoint: 'main' }
        });

        const encoder = device.createCommandEncoder();
        const pass = encoder.beginComputePass();
        pass.setPipeline(pipeline);
        pass.dispatchWorkgroups(2, 1, 1);
        pass.end();
        encoder.copyBufferToBuffer(src, 0, dst, 0, 16);
        device.queue.submit([encoder.finish()]);

        await dst.mapAsync(GPUMapMode.READ);
        const bytes = new Uint8Array(dst.getMappedRange());
        eq(bytes.length, 16);
        eq(bytes[0], 1);
        eq(bytes[15], 16);
        dst.unmap();
        src.destroy();
        dst.destroy();
        "#,
    );
    assert_eq!(res, "pass");
}

#[test]
fn webgpu_rejects_invalid_wgsl_alignment_and_error_scopes() {
    let mut agent = setup();
    let res = run_async(
        &mut agent,
        r#"
        const adapter = await navigator.gpu.requestAdapter();
        const device = await adapter.requestDevice();

        device.pushErrorScope('validation');
        let unalignedErr = '';
        try {
            device.createBuffer({
                size: 6,
                usage: GPUBufferUsage.COPY_DST,
                mappedAtCreation: true
            });
        } catch (e) {
            unalignedErr = e.name;
        }
        eq(unalignedErr, 'RangeError');
        const err = await device.popErrorScope();
        ok(err !== null && typeof err.message === 'string', 'captured validation error');

        let badShader = '';
        try {
            device.createShaderModule({ code: '#include <bad.h>' });
        } catch (e) {
            badShader = e.name;
        }
        ok(badShader.length > 0, 'invalid WGSL rejected');
        "#,
    );
    assert_eq!(res, "pass");
}
