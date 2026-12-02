# ADR 0114 — WebGL 1/2 and WebGPU/WGSL isolation across the GPU process boundary

Date: 2026-12-02
Status: Accepted for M11

## Context

`ADR 0068` and `ADR 0071` established Rustic's separate, broker-supervised GPU
process (`rustic-gpu` over `wgpu` for Vulkan, Metal, and Direct3D 12) so content
renderer processes never load host GPU drivers directly. M11 introduces WebGL 1
and 2 (`graphics.webgl`) and WebGPU/WGSL (`graphics.webgpu`), both of which
accept untrusted shaders, vertex/index buffers, textures, and command streams
from page scripts.

## Decision

1. **No GPU driver linkage inside `rustic-bindings` (content realm):**
   - `rustic-bindings` remains completely decoupled from `rustic-gpu` and `wgpu`.
   - `rustic-bindings::page::webgl` targets `rustic-raster::webgl::WebGlContext`,
     which validates GLSL ES 1.00/3.00 shaders, translates them deterministically
     into WGSL (`validate_and_translate_glsl`), enforces WebGL resource/draw
     budgets and origin tainting, and provides a deterministic safe-Rust
     software rasterizer reference path.
   - `rustic-bindings::page::webgpu` validates WebGPU descriptors, WGSL
     structure, 4-byte/8-byte alignment, resource budgets, error scopes, and
     `[SecureContext]` gating in the content realm before crossing the GPU IPC
     boundary.

2. **Sandboxed GPU-process WebGPU engine (`rustic-gpu::webgpu`):**
   - `WebGpuInstance`, `WebGpuAdapter`, and `WebGpuDevice` live inside
     `rustic-gpu`, enforce explicit `WebGpuLimits` with checked arithmetic and
     atomic rollback on limit/validation errors, validate WGSL entry points and
     `@workgroup_size` bounds structurally, and compile through `wgpu::Device`
     inside `wgpu::ErrorFilter::Validation` error scopes whenever a native or
     software GPU adapter is present.
   - Device loss (`lose_device`) transitions the device cleanly without panicking
     the GPU or browser process, preserving `ADR 0068` crash-recovery semantics.

3. **Wide-gamut and HDR color pipeline (`rustic-paint::color_management`):**
   - Color space transforms (`sRGB`, `LinearSrgb`, `DisplayP3`, `Rec2020`,
     `Rec2020Pq`, `Rec2020Hlg`), bounded ICC v2/v4 profile parsing, gamut
     mapping, and HDR tone mapping (`Reinhard`, `AcesFilmic`, `Hable`) execute
     in safe Rust with deterministic reference outputs.

## Alternatives considered

- **Linking `wgpu` directly into `rustic-bindings`**: rejected because it
  violates `ADR 0068` (exposing native graphics drivers inside the renderer
  sandbox) and bloats content-process memory and compile dependencies.
- **Passing raw GLSL directly to native OpenGL drivers**: rejected because
  native GLSL compilers are a major browser vulnerability surface and macOS/
  Direct3D 12 hosts standardize on Metal/D3D12 via WGSL.

## Consequences

- Renderer sandboxes remain free of direct GPU driver access.
- Every WebGL 1/2 shader passes through bounded validation and WGSL translation,
  and every WebGPU command/shader passes through strict validation and error
  scopes with deterministic software fallback on headless CI runners.

## Validation

- `crates/rustic-raster/src/webgl.rs` unit tests +
  `crates/rustic-bindings/tests/m11_webgl.rs`: WebGL 1/2 shaders, GLSL->WGSL
  translation, draw/readPixels, VAO/FBO, tainting, and budget tests.
- `crates/rustic-gpu/tests/m11_graphics_conformance.rs` +
  `crates/rustic-bindings/tests/m11_webgpu.rs`: WebGPU CTS-style validation,
  invalid WGSL rejection without panic, copy/compute/render passes, error
  scopes, device loss, Canvas 2D WPT-style tests, and compositor parity.
- `crates/rustic-paint/tests/color_management.rs`: transfer functions, matrix
  precision, gamut/HDR tone mapping, and ICC v2/v4 validation.

## Revisit trigger

Revisit when moving from synchronous command-buffer validation to shared-memory
ring-buffered WebGPU IPC streams in M12 (`PERF-*`).
