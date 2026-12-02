//! M11 `graphics.conformance` gate: WebGPU CTS, Canvas 2D WPT, and GPU/CPU
//! compositor parity conformance tests.

use rustic_gpu::webgpu::{
    BindGroupDescriptor, BindGroupEntry, BindGroupLayoutDescriptor, BindGroupLayoutEntry,
    BindingResource, BindingType, BufferDescriptor, BufferMapState, BufferUsage,
    ComputePipelineDescriptor, MapMode, RenderPipelineDescriptor, ShaderModuleDescriptor,
    ShaderStage, TextureDescriptor, TextureFormat, TextureUsage, WebGpuError, WebGpuErrorFilter,
    WebGpuInstance, WebGpuLimits, WgslStage, validate_wgsl_module,
};
use rustic_gpu::{AdapterChoice, Compositor, GpuError, Layer};
use rustic_raster::canvas::{
    Canvas2d, CanvasError, CanvasLimits, CanvasPath, CompositeOp, FillRule, ImageData,
    LinearGradient, parse_css_color,
};
use rustic_raster::{RasterLimits, Surface};

// ===========================================================================
// 1. WebGPU CTS-Style Conformance Tests
// ===========================================================================

#[test]
fn webgpu_cts_adapter_and_device_creation_and_limits() {
    let instance = WebGpuInstance::new();
    let adapter = instance
        .request_adapter(AdapterChoice::Any)
        .expect("AdapterChoice::Any must provide a native or reference adapter");
    assert_eq!(adapter.preferred_canvas_format(), TextureFormat::Bgra8Unorm);
    assert!(!adapter.info().name.is_empty());

    let adapter_limits = adapter.limits();
    let device = adapter
        .request_device(None)
        .expect("default device request succeeds");
    assert!(!device.is_lost());
    assert_eq!(device.allocated_bytes(), 0);
    assert_eq!(device.limits(), adapter_limits);

    // Requesting limits above adapter capabilities must fail cleanly.
    let mut excessive = adapter_limits;
    excessive.max_buffer_size = adapter_limits.max_buffer_size.saturating_add(1);
    assert!(matches!(
        adapter.request_device(Some(excessive)),
        Err(WebGpuError::LimitExceeded(_))
    ));
}

#[test]
fn webgpu_cts_wgsl_valid_compute_and_render_shaders() {
    let instance = WebGpuInstance::new();
    let adapter = instance.request_adapter(AdapterChoice::Any).unwrap();
    let mut device = adapter.request_device(None).unwrap();

    let compute_wgsl = r"
        /* outer /* nested */ comment */
        // line comment with @compute fn fake() {}
        @group(0) @binding(0) var<storage, read_write> data: array<u32>;

        @compute @workgroup_size(8u, 4u, 1u)
        fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
            data[gid.x] = data[gid.x] + 1u;
        }
    ";
    let comp_id = device
        .create_shader_module(&ShaderModuleDescriptor {
            label: Some("compute-valid".into()),
            code: compute_wgsl.into(),
        })
        .expect("valid compute WGSL compiles");
    let comp_mod = device.shader_module(comp_id).unwrap();
    let ep = comp_mod
        .entry_point("main", WgslStage::Compute)
        .expect("compute entry point extracted");
    assert_eq!(ep.workgroup_size, Some([8, 4, 1]));

    let render_wgsl = r"
        @vertex
        fn vs_main(@builtin(vertex_index) idx: u32) -> @builtin(position) vec4<f32> {
            return vec4<f32>(0.0, 0.0, 0.0, 1.0);
        }

        @fragment
        fn fs_main() -> @location(0) vec4<f32> {
            return vec4<f32>(1.0, 0.0, 0.0, 1.0);
        }
    ";
    let rend_id = device
        .create_shader_module(&ShaderModuleDescriptor {
            label: Some("render-valid".into()),
            code: render_wgsl.into(),
        })
        .expect("valid vertex+fragment WGSL compiles");
    let rend_mod = device.shader_module(rend_id).unwrap();
    assert!(rend_mod.entry_point("vs_main", WgslStage::Vertex).is_some());
    assert!(
        rend_mod
            .entry_point("fs_main", WgslStage::Fragment)
            .is_some()
    );
}

#[test]
fn webgpu_cts_wgsl_invalid_shaders_rejected_without_panic() {
    let limits = WebGpuLimits {
        max_shader_bytes: 512,
        max_shader_nesting: 4,
        max_compute_workgroup_size_x: 16,
        max_compute_workgroup_size_y: 16,
        max_compute_workgroup_size_z: 4,
        max_compute_invocations_per_workgroup: 64,
        ..WebGpuLimits::default()
    };

    let invalid_cases = [
        "",
        "   \n\t  ",
        "@compute @workgroup_size(1) fn main() {\0}",
        "@compute @workgroup_size(1) fn main() { }", // will be checked below as valid? No, omit this from invalid!
        "@compute @workgroup_size(1) fn main() { ( }",
        "@compute @workgroup_size(1) fn main() { { }",
        "/* unterminated comment @compute fn main() {}",
        "#include <stdio.h>\n@compute @workgroup_size(1) fn main() {}",
        "@compute @workgroup_size(1) fn main() { asm(\"nop\"); }",
        "@compute fn missing_wg_size() {}",
        "@vertex @workgroup_size(1) fn bad_vert() {}",
        "@vertex @fragment fn conflict() {}",
        "@vertex fn dup() {} @fragment fn dup() {}",
        "@compute @workgroup_size(0) fn zero_wg() {}",
        "@compute @workgroup_size(1, 2, 3, 4) fn too_many_dims() {}",
        "@compute @workgroup_size(32, 1, 1) fn x_too_large() {}",
        "@compute @workgroup_size(16, 16, 1) fn invocations_too_large() {}",
        "@compute @workgroup_size(1) fn deep() { { { { { } } } } }",
    ];

    for (idx, src) in invalid_cases.iter().enumerate() {
        if idx == 3 {
            // Sanity check: well-formed minimal shader passes.
            assert!(validate_wgsl_module(src, &limits).is_ok());
            continue;
        }
        assert!(
            validate_wgsl_module(src, &limits).is_err(),
            "case {idx} should have been rejected: {src:?}"
        );
    }

    // Oversized shader rejected with LimitExceeded.
    let huge = format!(
        "@compute @workgroup_size(1) fn f() {{ /* {} */ }}",
        "a".repeat(600)
    );
    assert!(matches!(
        validate_wgsl_module(&huge, &limits),
        Err(WebGpuError::LimitExceeded(_))
    ));

    // Device-level create_shader_module also catches invalid WGSL cleanly without panicking.
    let instance = WebGpuInstance::new();
    let adapter = instance.request_adapter(AdapterChoice::Any).unwrap();
    let mut device = adapter.request_device(None).unwrap();
    let err = device
        .create_shader_module(&ShaderModuleDescriptor {
            label: Some("broken".into()),
            code: "@compute fn missing_wg() {".into(),
        })
        .unwrap_err();
    assert!(matches!(err, WebGpuError::ShaderValidation(_)));
}

#[test]
fn webgpu_cts_buffer_usage_alignment_bounds_and_mapping() {
    let instance = WebGpuInstance::new();
    let adapter = instance.request_adapter(AdapterChoice::Any).unwrap();
    let mut device = adapter.request_device(None).unwrap();

    // Invalid usages.
    for bad_usage in [
        BufferUsage::from_bits(0),
        BufferUsage::from_bits(0x8000),
        BufferUsage::MAP_READ | BufferUsage::COPY_SRC,
        BufferUsage::MAP_WRITE | BufferUsage::COPY_DST,
        BufferUsage::MAP_READ | BufferUsage::MAP_WRITE,
    ] {
        assert!(matches!(
            device.create_buffer(&BufferDescriptor {
                label: None,
                size: 16,
                usage: bad_usage,
                mapped_at_creation: false,
            }),
            Err(WebGpuError::Validation(_))
        ));
    }

    // mapped_at_creation requires 4-byte multiple size.
    assert!(matches!(
        device.create_buffer(&BufferDescriptor {
            label: None,
            size: 6,
            usage: BufferUsage::COPY_SRC,
            mapped_at_creation: true,
        }),
        Err(WebGpuError::Validation(_))
    ));

    // Create valid writeable buffer and test alignment / bounds on write_buffer.
    let buf = device
        .create_buffer(&BufferDescriptor {
            label: Some("dst".into()),
            size: 16,
            usage: BufferUsage::COPY_DST | BufferUsage::COPY_SRC,
            mapped_at_creation: false,
        })
        .unwrap();

    // Unaligned offset & unaligned length rejected.
    assert!(matches!(
        device.queue().write_buffer(buf, 2, &[1, 2, 3, 4]),
        Err(WebGpuError::Validation(_))
    ));
    assert!(matches!(
        device.queue().write_buffer(buf, 0, &[1, 2, 3]),
        Err(WebGpuError::Validation(_))
    ));
    // Out of bounds rejected.
    assert!(matches!(
        device.queue().write_buffer(buf, 12, &[0u8; 8]),
        Err(WebGpuError::Validation(_))
    ));

    // Mapping without MAP_READ/MAP_WRITE rejected.
    assert!(matches!(
        device.map_buffer(buf, MapMode::Read),
        Err(WebGpuError::Validation(_))
    ));
}

#[test]
fn webgpu_cts_copy_buffer_to_buffer_and_clear_roundtrip() {
    let instance = WebGpuInstance::new();
    let adapter = instance.request_adapter(AdapterChoice::Any).unwrap();
    let mut device = adapter.request_device(None).unwrap();

    let src = device
        .create_buffer(&BufferDescriptor {
            label: Some("src".into()),
            size: 32,
            usage: BufferUsage::COPY_DST | BufferUsage::COPY_SRC,
            mapped_at_creation: false,
        })
        .unwrap();
    let readback = device
        .create_buffer(&BufferDescriptor {
            label: Some("readback".into()),
            size: 32,
            usage: BufferUsage::COPY_DST | BufferUsage::MAP_READ,
            mapped_at_creation: false,
        })
        .unwrap();

    let payload: [u8; 16] = [
        0x10, 0x20, 0x30, 0x40, 0x55, 0x66, 0x77, 0x88, 0xAA, 0xBB, 0xCC, 0xDD, 0x01, 0x02, 0x03,
        0x04,
    ];
    device.queue().write_buffer(src, 8, &payload).unwrap();

    let mut enc = device.create_command_encoder(Some("copy")).unwrap();
    // Self-copy and unaligned copy rejected at encode time.
    assert!(matches!(
        enc.copy_buffer_to_buffer(src, 0, src, 0, 8),
        Err(WebGpuError::Validation(_))
    ));
    assert!(matches!(
        enc.copy_buffer_to_buffer(src, 2, readback, 0, 8),
        Err(WebGpuError::Validation(_))
    ));

    enc.copy_buffer_to_buffer(src, 8, readback, 8, 16).unwrap();
    let cb = enc.finish().unwrap();
    // Double finish rejected.
    assert!(matches!(enc.finish(), Err(WebGpuError::InvalidState(_))));

    device.queue().submit(&[cb]).unwrap();

    device.map_buffer(readback, MapMode::Read).unwrap();
    assert_eq!(
        device.buffer(readback).unwrap().map_state(),
        BufferMapState::Mapped(MapMode::Read)
    );
    let mapped = device.get_mapped_range(readback, 8, Some(16)).unwrap();
    assert_eq!(mapped, &payload);
    device.unmap_buffer(readback).unwrap();

    // Atomic submission: if second command in a batch is invalid (e.g. out-of-bounds copy),
    // the first command (clear_buffer) must NOT mutate `readback`.
    let mut bad_enc = device.create_command_encoder(Some("atomic-fail")).unwrap();
    bad_enc.clear_buffer(readback, 8, 16).unwrap();
    bad_enc
        .copy_buffer_to_buffer(src, 0, readback, 24, 16)
        .unwrap(); // 24 + 16 = 40 > 32
    let bad_cb = bad_enc.finish().unwrap();
    assert!(matches!(
        device.queue().submit(&[bad_cb]),
        Err(WebGpuError::Validation(_))
    ));

    // Verify `readback` still holds `payload` intact.
    device.map_buffer(readback, MapMode::Read).unwrap();
    assert_eq!(
        device.get_mapped_range(readback, 8, Some(16)).unwrap(),
        &payload
    );
    device.unmap_buffer(readback).unwrap();

    // Valid clear_buffer zeroes the range.
    let mut clear_enc = device.create_command_encoder(Some("clear")).unwrap();
    clear_enc.clear_buffer(readback, 8, 16).unwrap();
    let clear_cb = clear_enc.finish().unwrap();
    device.queue().submit(&[clear_cb]).unwrap();

    device.map_buffer(readback, MapMode::Read).unwrap();
    assert_eq!(
        device.get_mapped_range(readback, 8, Some(16)).unwrap(),
        &[0u8; 16]
    );
    device.unmap_buffer(readback).unwrap();
}

#[test]
fn webgpu_cts_compute_and_render_pass_validation() {
    let instance = WebGpuInstance::new();
    let adapter = instance.request_adapter(AdapterChoice::Any).unwrap();
    let mut device = adapter.request_device(None).unwrap();

    let storage = device
        .create_buffer(&BufferDescriptor {
            label: Some("storage".into()),
            size: 64,
            usage: BufferUsage::STORAGE | BufferUsage::COPY_DST,
            mapped_at_creation: false,
        })
        .unwrap();
    let vertex = device
        .create_buffer(&BufferDescriptor {
            label: Some("vertex".into()),
            size: 48,
            usage: BufferUsage::VERTEX,
            mapped_at_creation: false,
        })
        .unwrap();
    let target_tex = device
        .create_texture(&TextureDescriptor {
            label: Some("color".into()),
            width: 64,
            height: 64,
            depth_or_array_layers: 1,
            mip_level_count: 1,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::RENDER_ATTACHMENT | TextureUsage::COPY_SRC,
        })
        .unwrap();

    let bgl = device
        .create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("bgl".into()),
            entries: vec![BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStage::COMPUTE,
                ty: BindingType::StorageBuffer { read_only: false },
            }],
        })
        .unwrap();
    let bg = device
        .create_bind_group(&BindGroupDescriptor {
            label: Some("bg".into()),
            layout: bgl,
            entries: vec![BindGroupEntry {
                binding: 0,
                resource: BindingResource::Buffer {
                    buffer: storage,
                    offset: 0,
                    size: None,
                },
            }],
        })
        .unwrap();

    let shader = device
        .create_shader_module(&ShaderModuleDescriptor {
            label: Some("all".into()),
            code: r"
                @compute @workgroup_size(8, 8)
                fn cs_main() {}

                @vertex
                fn vs_main() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); }

                @fragment
                fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }
            "
            .into(),
        })
        .unwrap();

    let comp_pipe = device
        .create_compute_pipeline(&ComputePipelineDescriptor {
            label: Some("comp".into()),
            bind_group_layouts: vec![bgl],
            module: shader,
            entry_point: "cs_main".into(),
        })
        .unwrap();
    let rend_pipe = device
        .create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("rend".into()),
            bind_group_layouts: vec![],
            vertex_module: shader,
            vertex_entry_point: "vs_main".into(),
            fragment_module: Some(shader),
            fragment_entry_point: Some("fs_main".into()),
            color_format: TextureFormat::Rgba8Unorm,
        })
        .unwrap();

    let mut enc = device.create_command_encoder(Some("passes")).unwrap();
    {
        let mut cpass = enc.begin_compute_pass().unwrap();
        // Dispatch without pipeline fails.
        assert!(matches!(
            cpass.dispatch_workgroups(1, 1, 1),
            Err(WebGpuError::Validation(_))
        ));
        cpass.set_pipeline(comp_pipe).unwrap();
        cpass.set_bind_group(0, bg).unwrap();
        // Excessive workgroup dispatch fails with LimitExceeded.
        assert!(matches!(
            cpass.dispatch_workgroups(u32::MAX, 1, 1),
            Err(WebGpuError::LimitExceeded(_))
        ));
        cpass.dispatch_workgroups(4, 4, 1).unwrap();
        cpass.end().unwrap();
    }
    {
        let mut rpass = enc
            .begin_render_pass(target_tex, Some([0.0, 0.0, 0.0, 1.0]))
            .unwrap();
        rpass.set_pipeline(rend_pipe).unwrap();
        rpass.set_vertex_buffer(0, vertex, 0, None).unwrap();
        rpass.draw(3, 1, 0, 0).unwrap();
        rpass.end().unwrap();
    }
    let cb = enc.finish().unwrap();
    device.queue().submit(&[cb]).unwrap();
    assert_eq!(device.submitted_passes(), 2);
}

#[test]
fn webgpu_cts_error_scopes_and_device_loss() {
    let instance = WebGpuInstance::new();
    let adapter = instance.request_adapter(AdapterChoice::Any).unwrap();
    let mut device = adapter.request_device(None).unwrap();

    // Popping without a pushed scope fails.
    assert!(matches!(
        device.pop_error_scope(),
        Err(WebGpuError::InvalidState(_))
    ));

    device
        .push_error_scope(WebGpuErrorFilter::Validation)
        .unwrap();
    let _ = device.create_buffer(&BufferDescriptor {
        label: None,
        size: 16,
        usage: BufferUsage::from_bits(0),
        mapped_at_creation: false,
    });
    let captured = device.pop_error_scope().unwrap();
    assert!(matches!(captured, Some(WebGpuError::Validation(_))));

    // Clean scope returns None.
    device
        .push_error_scope(WebGpuErrorFilter::Validation)
        .unwrap();
    assert_eq!(device.pop_error_scope().unwrap(), None);

    // Device loss blocks all subsequent operations.
    device.lose_device();
    assert!(device.is_lost());
    assert_eq!(
        device.create_buffer(&BufferDescriptor {
            label: None,
            size: 16,
            usage: BufferUsage::COPY_SRC,
            mapped_at_creation: false,
        }),
        Err(WebGpuError::DeviceLost)
    );
    assert!(matches!(
        device.create_command_encoder(None),
        Err(WebGpuError::DeviceLost)
    ));
}

#[test]
fn webgpu_cts_resource_budget_atomicity_and_reclaim() {
    let instance = WebGpuInstance::new();
    let adapter = instance.request_adapter(AdapterChoice::Any).unwrap();
    let limits = WebGpuLimits {
        max_buffer_size: 1024,
        max_total_allocated_bytes: 1024,
        ..adapter.limits()
    };
    let mut device = adapter.request_device(Some(limits)).unwrap();

    let b1 = device
        .create_buffer(&BufferDescriptor {
            label: Some("b1".into()),
            size: 512,
            usage: BufferUsage::COPY_SRC,
            mapped_at_creation: false,
        })
        .unwrap();
    assert_eq!(device.allocated_bytes(), 512);

    // 16x8 RGBA8 = 512 bytes -> exact budget boundary succeeds.
    let t1 = device
        .create_texture(&TextureDescriptor {
            label: Some("t1".into()),
            width: 16,
            height: 8,
            depth_or_array_layers: 1,
            mip_level_count: 1,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::TEXTURE_BINDING,
        })
        .unwrap();
    assert_eq!(device.allocated_bytes(), 1024);

    // Even 4 more bytes must fail atomically with OutOfMemory.
    device
        .push_error_scope(WebGpuErrorFilter::OutOfMemory)
        .unwrap();
    assert!(matches!(
        device.create_buffer(&BufferDescriptor {
            label: Some("overflow".into()),
            size: 4,
            usage: BufferUsage::COPY_SRC,
            mapped_at_creation: false,
        }),
        Err(WebGpuError::OutOfMemory(_))
    ));
    assert_eq!(device.allocated_bytes(), 1024);
    assert!(matches!(
        device.pop_error_scope().unwrap(),
        Some(WebGpuError::OutOfMemory(_))
    ));

    // Destroying b1 & t1 reclaims exact bytes.
    device.destroy_buffer(b1).unwrap();
    assert_eq!(device.allocated_bytes(), 512);
    device.destroy_texture(t1).unwrap();
    assert_eq!(device.allocated_bytes(), 0);

    // Allocation succeeds again after reclamation.
    let _b2 = device
        .create_buffer(&BufferDescriptor {
            label: Some("b2".into()),
            size: 1024,
            usage: BufferUsage::COPY_DST,
            mapped_at_creation: false,
        })
        .unwrap();
    assert_eq!(device.allocated_bytes(), 1024);
}

// ===========================================================================
// 2. Canvas 2D WPT-Style Conformance Tests
// ===========================================================================

#[test]
fn canvas_wpt_fill_clear_rect_and_image_data_roundtrip() {
    let mut canvas = Canvas2d::new(16, 16, CanvasLimits::default()).unwrap();
    assert!(canvas.set_fill_style_css("#ff0000"));
    canvas.fill_rect(0.0, 0.0, 16.0, 16.0).unwrap();

    let p = canvas.pixel(4, 4).unwrap();
    assert_eq!((p.r, p.g, p.b, p.a), (255, 0, 0, 255));

    // Clear inner 8x8 region.
    canvas.clear_rect(4.0, 4.0, 8.0, 8.0).unwrap();
    let cleared = canvas.pixel(5, 5).unwrap();
    assert_eq!((cleared.r, cleared.g, cleared.b, cleared.a), (0, 0, 0, 0));
    let border = canvas.pixel(1, 1).unwrap();
    assert_eq!((border.r, border.g, border.b, border.a), (255, 0, 0, 255));

    // getImageData / putImageData roundtrip.
    let img = canvas.get_image_data(0, 0, 4, 4).unwrap();
    assert_eq!(img.data().len(), 4 * 4 * 4);
    assert_eq!(&img.data()[0..4], &[255, 0, 0, 255]);

    let green =
        ImageData::from_rgba(2, 2, [0, 255, 0, 255].repeat(4), RasterLimits::default()).unwrap();
    canvas.put_image_data(&green, 6, 6, None).unwrap();
    let gp = canvas.pixel(6, 6).unwrap();
    assert_eq!((gp.r, gp.g, gp.b, gp.a), (0, 255, 0, 255));
}

#[test]
fn canvas_wpt_transform_save_restore_and_clip() {
    let mut canvas = Canvas2d::new(20, 20, CanvasLimits::default()).unwrap();
    canvas.save().unwrap();
    canvas.translate(5.0, 5.0);
    canvas.scale(2.0, 2.0);

    // Clip to [0, 0, 4, 4] in transformed space -> [5, 5, 8, 8] in device pixels.
    canvas.begin_path();
    canvas.rect(0.0, 0.0, 4.0, 4.0);
    canvas.clip(FillRule::NonZero).unwrap();

    assert!(canvas.set_fill_style_css("#0000ff"));
    canvas.fill_rect(-10.0, -10.0, 30.0, 30.0).unwrap();
    canvas.restore();

    // Inside clip [5..13, 5..13] is solid blue; outside clip is transparent.
    let inside = canvas.pixel(8, 8).unwrap();
    assert_eq!((inside.r, inside.g, inside.b, inside.a), (0, 0, 255, 255));
    let outside = canvas.pixel(2, 2).unwrap();
    assert_eq!((outside.r, outside.g, outside.b, outside.a), (0, 0, 0, 0));

    // After restore, transform is identity again.
    let tf = canvas.get_transform();
    assert!((tf.a - 1.0).abs() < 1e-9 && (tf.e).abs() < 1e-9);
}

#[test]
fn canvas_wpt_compositing_and_global_alpha() {
    let mut canvas = Canvas2d::new(10, 10, CanvasLimits::default()).unwrap();
    assert!(canvas.set_fill_style_css("#ff0000"));
    canvas.fill_rect(0.0, 0.0, 10.0, 10.0).unwrap();

    // Source-over 50% blue over opaque red -> purple (~128, 0, 128, 255).
    canvas.set_global_alpha(0.5);
    canvas.set_global_composite_operation(CompositeOp::SourceOver);
    assert!(canvas.set_fill_style_css("#0000ff"));
    canvas.fill_rect(0.0, 0.0, 10.0, 10.0).unwrap();
    let blended = canvas.pixel(5, 5).unwrap();
    assert!(blended.r > 100 && blended.r < 155);
    assert_eq!(blended.g, 0);
    assert!(blended.b > 100 && blended.b < 155);
    assert_eq!(blended.a, 255);

    // Copy replaces destination completely.
    canvas.set_global_alpha(1.0);
    canvas.set_global_composite_operation(CompositeOp::Copy);
    assert!(canvas.set_fill_style_css("#00ff00"));
    canvas.fill_rect(0.0, 0.0, 10.0, 10.0).unwrap();
    let copied = canvas.pixel(5, 5).unwrap();
    assert_eq!((copied.r, copied.g, copied.b, copied.a), (0, 255, 0, 255));
}

#[test]
fn canvas_wpt_linear_gradient_and_path_fill() {
    let mut canvas = Canvas2d::new(32, 16, CanvasLimits::default()).unwrap();
    let mut grad = LinearGradient::new(0.0, 0.0, 32.0, 0.0).unwrap();
    grad.add_color_stop(0.0, parse_css_color("#ff0000").unwrap())
        .unwrap();
    grad.add_color_stop(1.0, parse_css_color("#0000ff").unwrap())
        .unwrap();
    canvas.set_fill_style(grad);

    let mut path = CanvasPath::new();
    path.rect(0.0, 0.0, 32.0, 16.0);
    canvas.fill_path(&path, FillRule::NonZero).unwrap();

    let left = canvas.pixel(1, 8).unwrap();
    let mid = canvas.pixel(16, 8).unwrap();
    let right = canvas.pixel(30, 8).unwrap();
    assert!(left.r > 220 && left.b < 35);
    assert!(mid.r > 100 && mid.b > 100);
    assert!(right.b > 220 && right.r < 35);
}

#[test]
fn canvas_wpt_budget_limits_and_atomicity() {
    let tight = CanvasLimits {
        raster: RasterLimits {
            max_width: 64,
            max_height: 64,
            ..RasterLimits::default()
        },
        max_state_depth: 2,
        ..CanvasLimits::default()
    };
    // Oversized surface rejected.
    assert_eq!(
        Canvas2d::new(128, 128, tight).unwrap_err(),
        CanvasError::SurfaceSize
    );

    let mut canvas = Canvas2d::new(8, 8, tight).unwrap();
    canvas.save().unwrap();
    canvas.save().unwrap();
    assert_eq!(canvas.save(), Err(CanvasError::StateStackLimit));
    assert_eq!(canvas.state_depth(), 2);

    // Invalid ImageData length rejected.
    assert_eq!(
        ImageData::from_rgba(2, 2, vec![0; 5], RasterLimits::default()),
        Err(CanvasError::InvalidImageData)
    );
}

// ===========================================================================
// 3. Compositor GPU/CPU Parity Conformance Gate
// ===========================================================================

#[test]
fn compositor_conformance_cpu_gpu_parity_and_validation() {
    let page = Surface::from_premultiplied(
        16,
        16,
        [20, 40, 60, 255].repeat(16 * 16),
        RasterLimits::default(),
    )
    .unwrap();
    let frame = Surface::from_premultiplied(
        8,
        8,
        [100, 50, 25, 255].repeat(8 * 8),
        RasterLimits::default(),
    )
    .unwrap();
    let coverage = vec![128u8; 8 * 8];
    let layer = Layer {
        frame: &frame,
        rect: (4, 4, 8, 8),
        coverage: &coverage,
    };

    let mut cpu_ref = page.clone();
    cpu_ref
        .add_frame(layer.frame, layer.rect, layer.coverage)
        .unwrap();

    // Verify CPU reference composited inside [4..12, 4..12] and preserved border.
    assert_eq!(&cpu_ref.premultiplied()[0..4], &[20, 40, 60, 255]);
    let inner_offset = (4 * 16 + 4) * 4;
    assert_ne!(
        &cpu_ref.premultiplied()[inner_offset..inner_offset + 4],
        &[20, 40, 60, 255]
    );

    if let Ok(gpu) = Compositor::open(AdapterChoice::Any) {
        let gpu_out = gpu.composite(&page, &[layer]).unwrap();
        assert_eq!(gpu_out.premultiplied(), cpu_ref.premultiplied());

        // Out-of-bounds layer rejected with GpuError::Invalid.
        let bad = Layer {
            frame: &frame,
            rect: (12, 12, 8, 8),
            coverage: &coverage,
        };
        assert_eq!(gpu.composite(&page, &[bad]).err(), Some(GpuError::Invalid));
    }
}
