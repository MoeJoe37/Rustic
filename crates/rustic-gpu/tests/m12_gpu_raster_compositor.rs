//! M12 `perf.raster` (PERF-08) integration tests: GPU tile rasterizer,
//! bounded LRU tile cache, off-main-thread compositor, threaded scroll
//! predictor, and frame-budget pacer.

use std::thread;
use std::time::Duration;

use rustic_gpu::Layer;
use rustic_gpu::threaded_compositor::{
    CompositorCommand, CompositorThreadConfig, DamageRect, FrameBudgetPacer, FrameRateTarget,
    GpuTileRasterizer, LayerTransform, OffMainThreadCompositor, OwnedLayer, ScrollError,
    ScrollLayer, StickyConstraints, ThreadedScroller, TileCache, TileCommand, TileConfig,
    TileCoord, TileError, TileHash,
};
use rustic_raster::{RasterLimits, Surface};

/// Deterministic xorshift generator so fixtures are identical on every target.
struct Rng(u64);

impl Rng {
    fn next_u8(&mut self) -> u8 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 24) as u8
    }

    fn premultiplied_surface(&mut self, width: u32, height: u32) -> Surface {
        let mut pixels = Vec::with_capacity((width as usize) * (height as usize) * 4);
        for _ in 0..(width as usize) * (height as usize) {
            let alpha = match self.next_u8() % 4 {
                0 => 0,
                1 => 255,
                _ => self.next_u8(),
            };
            for _ in 0..3 {
                let raw = self.next_u8();
                pixels.push((u16::from(raw) % (u16::from(alpha) + 1)) as u8);
            }
            pixels.push(alpha);
        }
        Surface::from_premultiplied(width, height, pixels, RasterLimits::default()).unwrap()
    }

    fn coverage(&mut self, len: usize) -> Vec<u8> {
        (0..len)
            .map(|_| match self.next_u8() % 3 {
                0 => 0,
                1 => 255,
                _ => self.next_u8(),
            })
            .collect()
    }
}

fn solid_surface(width: u32, height: u32, rgba: [u8; 4]) -> Surface {
    let mut pixels = Vec::with_capacity((width as usize) * (height as usize) * 4);
    for _ in 0..(width as usize) * (height as usize) {
        pixels.extend_from_slice(&rgba);
    }
    Surface::from_premultiplied(width, height, pixels, RasterLimits::default()).unwrap()
}

fn reference_composite(page: &Surface, layers: &[Layer<'_>]) -> Surface {
    let mut out = page.clone();
    for layer in layers {
        out.add_frame(layer.frame, layer.rect, layer.coverage)
            .unwrap();
    }
    out
}

#[test]
fn gpu_tile_rasterizer_is_byte_exact_with_surface_add_frame() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    type LayerSpec = ((u32, u32), (u32, u32, u32, u32));
    let cases: &[((u32, u32), u32, &[LayerSpec])] = &[
        ((1, 1), 256, &[((1, 1), (0, 0, 1, 1))]),
        (
            (37, 23),
            16,
            &[((10, 7), (3, 4, 20, 15)), ((37, 23), (0, 0, 37, 23))],
        ),
        (
            (130, 95),
            32,
            &[
                ((12, 9), (110, 80, 20, 15)),
                ((1, 1), (0, 0, 130, 1)),
                ((5, 9), (10, 10, 0, 5)),
                ((40, 30), (25, 20, 80, 60)),
            ],
        ),
        (
            (300, 260),
            64,
            &[
                ((120, 90), (17, 33, 150, 100)),
                ((50, 50), (100, 50, 120, 140)),
                ((64, 64), (200, 180, 100, 80)),
            ],
        ),
        (
            (512, 300),
            256,
            &[((80, 60), (240, 220, 100, 70)), ((30, 30), (0, 0, 512, 20))],
        ),
    ];

    for (idx, &((width, height), tile_size, specs)) in cases.iter().enumerate() {
        let page = rng.premultiplied_surface(width, height);
        let frames: Vec<Surface> = specs
            .iter()
            .map(|&((fw, fh), _)| rng.premultiplied_surface(fw, fh))
            .collect();
        let coverages: Vec<Vec<u8>> = specs
            .iter()
            .map(|&(_, (_, _, w, h))| rng.coverage((w as usize) * (h as usize)))
            .collect();
        let layers: Vec<Layer<'_>> = specs
            .iter()
            .enumerate()
            .map(|(i, &(_, rect))| Layer {
                frame: &frames[i],
                rect,
                coverage: &coverages[i],
            })
            .collect();

        let expected = reference_composite(&page, &layers);
        let mut rasterizer = GpuTileRasterizer::new(TileConfig {
            tile_size,
            ..TileConfig::default()
        })
        .unwrap();
        let out = rasterizer.rasterize_frame(&page, &layers, None).unwrap();

        assert_eq!(
            out.surface.premultiplied(),
            expected.premultiplied(),
            "case {idx} diverged from Surface::add_frame"
        );
        assert_eq!(out.reused_tiles, 0);
        assert_eq!(out.rasterized_tiles, out.total_tiles);
        assert!(!out.command_batch.commands.is_empty());
        assert_eq!(
            out.command_batch.commands.len(),
            out.command_batch.dispatches.len()
        );
        let wgsl = out.command_batch.generate_wgsl_source();
        assert!(wgsl.contains("@compute @workgroup_size(8, 8)"));
        assert!(wgsl.contains("tile_clip_composite"));
    }
}

#[test]
fn solid_fill_optimization_emits_wgsl_and_matches_reference() {
    let page = solid_surface(128, 128, [12, 24, 36, 255]);
    let frame = solid_surface(32, 32, [100, 50, 25, 255]);
    let coverage = vec![200u8; 32 * 32];
    let layers = [Layer {
        frame: &frame,
        rect: (16, 16, 32, 32),
        coverage: &coverage,
    }];

    let expected = reference_composite(&page, &layers);
    let mut rasterizer = GpuTileRasterizer::new(TileConfig {
        tile_size: 64,
        ..TileConfig::default()
    })
    .unwrap();
    let out = rasterizer.rasterize_frame(&page, &layers, None).unwrap();
    assert_eq!(out.surface.premultiplied(), expected.premultiplied());
    assert!(
        out.command_batch
            .commands
            .iter()
            .any(|cmd| matches!(cmd, TileCommand::SolidFill { .. }))
    );
    assert!(
        out.command_batch
            .commands
            .iter()
            .any(|cmd| matches!(cmd, TileCommand::ClipComposite { .. }))
    );
    let wgsl = out.command_batch.generate_wgsl_source();
    assert!(wgsl.contains("fn tile_solid_fill"));
    assert!(wgsl.contains("fn tile_clip_composite"));
}

#[test]
fn localized_damage_reuses_over_80_percent_of_tiles() {
    let mut rng = Rng(0xDEAD_BEEF_CAFE_BABE);
    // 512x512 with 64x64 tiles -> 8x8 = 64 tiles.
    let page = rng.premultiplied_surface(512, 512);
    let frame_a = solid_surface(32, 32, [20, 40, 60, 255]);
    let frame_b = solid_surface(32, 32, [90, 80, 70, 255]);
    let cov = vec![255u8; 32 * 32];

    let mut rasterizer = GpuTileRasterizer::new(TileConfig {
        tile_size: 64,
        ..TileConfig::default()
    })
    .unwrap();

    // Frame 1: cold cache, all 64 tiles rasterized.
    let layers_1 = [Layer {
        frame: &frame_a,
        rect: (8, 8, 32, 32),
        coverage: &cov,
    }];
    let out1 = rasterizer.rasterize_frame(&page, &layers_1, None).unwrap();
    assert_eq!(out1.total_tiles, 64);
    assert_eq!(out1.reused_tiles, 0);
    assert_eq!(out1.rasterized_tiles, 64);

    // Frame 2: localized edit inside tile (0, 0) without explicit damage rects
    // (content-hash reuse).
    let layers_2 = [Layer {
        frame: &frame_b,
        rect: (8, 8, 32, 32),
        coverage: &cov,
    }];
    let out2 = rasterizer.rasterize_frame(&page, &layers_2, None).unwrap();
    assert_eq!(out2.total_tiles, 64);
    assert_eq!(out2.rasterized_tiles, 1);
    assert_eq!(out2.reused_tiles, 63);
    assert!(
        (out2.reused_tiles as f64 / out2.total_tiles as f64) > 0.80,
        "expected >80% tile reuse"
    );
    assert_eq!(
        out2.surface.premultiplied(),
        reference_composite(&page, &layers_2).premultiplied()
    );

    // Frame 3: localized edit with explicit DamageRect touching only tile (0, 0).
    let damage = [DamageRect::new(8, 8, 32, 32)];
    let out3 = rasterizer
        .rasterize_frame(&page, &layers_1, Some(&damage))
        .unwrap();
    assert_eq!(out3.rasterized_tiles, 1);
    assert_eq!(out3.reused_tiles, 63);
    assert_eq!(
        out3.surface.premultiplied(),
        reference_composite(&page, &layers_1).premultiplied()
    );

    // Frame 4: completely identical frame reuses 100% of tiles.
    let out4 = rasterizer.rasterize_frame(&page, &layers_1, None).unwrap();
    assert_eq!(out4.reused_tiles, 64);
    assert_eq!(out4.rasterized_tiles, 0);
}

#[test]
fn tile_and_memory_budget_boundaries_and_lru_eviction() {
    // Exact frame tile-count boundary: 128x128 with 64x64 tiles = 4 tiles.
    let page_4 = solid_surface(128, 128, [0, 0, 0, 255]);
    let exact_bytes = 128 * 128 * 4;
    let mut rasterizer = GpuTileRasterizer::new(TileConfig {
        tile_size: 64,
        max_tiles_per_frame: 4,
        max_cache_tiles: 4,
        max_memory_bytes: exact_bytes,
        raster_limits: RasterLimits::default(),
    })
    .unwrap();
    assert!(rasterizer.rasterize_frame(&page_4, &[], None).is_ok());

    // 1 byte below frame memory budget -> atomic MemoryBudgetExceeded.
    let mut tight_mem = GpuTileRasterizer::new(TileConfig {
        tile_size: 64,
        max_tiles_per_frame: 4,
        max_cache_tiles: 4,
        max_memory_bytes: exact_bytes - 1,
        raster_limits: RasterLimits::default(),
    })
    .unwrap();
    assert_eq!(
        tight_mem.rasterize_frame(&page_4, &[], None).err(),
        Some(TileError::MemoryBudgetExceeded {
            required: exact_bytes,
            limit: exact_bytes - 1,
        })
    );
    assert!(tight_mem.cache().is_empty());

    // 1 tile above max_tiles_per_frame -> atomic TileLimitExceeded.
    let page_6 = solid_surface(192, 128, [0, 0, 0, 255]);
    assert_eq!(
        rasterizer.rasterize_frame(&page_6, &[], None).err(),
        Some(TileError::MemoryBudgetExceeded {
            required: 192 * 128 * 4,
            limit: exact_bytes,
        })
    );
    let mut tight_tiles = GpuTileRasterizer::new(TileConfig {
        tile_size: 64,
        max_tiles_per_frame: 5,
        max_cache_tiles: 5,
        max_memory_bytes: 1024 * 1024,
        raster_limits: RasterLimits::default(),
    })
    .unwrap();
    assert_eq!(
        tight_tiles.rasterize_frame(&page_6, &[], None).err(),
        Some(TileError::TileLimitExceeded {
            required: 6,
            limit: 5,
        })
    );

    // Invalid layer fails atomically without mutating existing cache.
    let cached_before = rasterizer.cache().len();
    let bad_frame = solid_surface(4, 4, [10, 10, 10, 255]);
    let bad_cov = vec![255u8; 4]; // wrong length for 4x4 rect
    let bad_layer = Layer {
        frame: &bad_frame,
        rect: (0, 0, 4, 4),
        coverage: &bad_cov,
    };
    assert_eq!(
        rasterizer
            .rasterize_frame(&page_4, &[bad_layer], None)
            .err(),
        Some(TileError::InvalidLayer)
    );
    assert_eq!(rasterizer.cache().len(), cached_before);

    // Direct LRU eviction check on TileCache (max 2 tiles, 64 bytes max).
    let mut cache = TileCache::new(2, 64).unwrap();
    let tile_a = TileCoord::new(0, 0);
    let tile_b = TileCoord::new(1, 0);
    let tile_c = TileCoord::new(2, 0);
    cache
        .insert(tile_a, 2, 2, TileHash(1), vec![0; 16])
        .unwrap();
    cache
        .insert(tile_b, 2, 2, TileHash(2), vec![0; 16])
        .unwrap();
    // Touch tile_a so tile_b becomes least-recently-used.
    assert!(cache.get_matching(tile_a, 2, 2, TileHash(1)).is_some());
    cache
        .insert(tile_c, 2, 2, TileHash(3), vec![0; 16])
        .unwrap();
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.evictions(), 1);
    assert!(cache.get_matching(tile_a, 2, 2, TileHash(1)).is_some());
    assert!(cache.get_matching(tile_b, 2, 2, TileHash(2)).is_none());
    assert!(cache.get_matching(tile_c, 2, 2, TileHash(3)).is_some());
    assert_eq!(cache.used_bytes(), 32);

    // Single tile exceeding cache memory budget is rejected cleanly.
    assert_eq!(
        cache.insert(TileCoord::new(3, 0), 8, 8, TileHash(4), vec![0; 256]),
        Err(TileError::MemoryBudgetExceeded {
            required: 256,
            limit: 64,
        })
    );
    assert_eq!(cache.len(), 2);
}

#[test]
fn off_main_thread_compositor_commits_scrolls_transforms_and_shuts_down_cleanly() {
    let main_tid = thread::current().id();
    let scroll_layer =
        ScrollLayer::new(1, (1000.0, 2000.0), (256.0, 256.0), (0.0, 0.0), None).unwrap();
    let config = CompositorThreadConfig {
        tile_config: TileConfig {
            tile_size: 64,
            ..TileConfig::default()
        },
        frame_rate: FrameRateTarget::Hz120,
        command_queue_capacity: 16,
        result_queue_capacity: 16,
        initial_scroll_layers: vec![scroll_layer],
        ..CompositorThreadConfig::default()
    };

    let compositor = OffMainThreadCompositor::spawn(config).unwrap();

    let page = solid_surface(256, 256, [10, 20, 30, 255]);
    let frame = solid_surface(48, 48, [120, 60, 30, 255]);
    let coverage = vec![255u8; 48 * 48];
    let owned_layer = OwnedLayer {
        layer_id: 1,
        frame: frame.clone(),
        rect: (64, 64, 48, 48),
        coverage: coverage.clone(),
    };

    let expected_commit = reference_composite(
        &page,
        &[Layer {
            frame: &frame,
            rect: (64, 64, 48, 48),
            coverage: &coverage,
        }],
    );

    compositor
        .send(CompositorCommand::CommitFrame {
            frame_id: 1,
            page,
            layers: vec![owned_layer],
            damage: None,
        })
        .unwrap();

    // Queue multiple off-main-thread ScrollBy updates and a SetTransform while
    // simulating main-thread work.
    compositor
        .send(CompositorCommand::ScrollBy {
            layer_id: 1,
            delta_x: 16.0,
            delta_y: 24.0,
        })
        .unwrap();
    compositor
        .send(CompositorCommand::ScrollBy {
            layer_id: 1,
            delta_x: 16.0,
            delta_y: 24.0,
        })
        .unwrap();
    compositor
        .send(CompositorCommand::ScrollBy {
            layer_id: 1,
            delta_x: -1000.0, // clamps cleanly to 0
            delta_y: 12.0,
        })
        .unwrap();
    compositor
        .send(CompositorCommand::SetTransform {
            layer_id: 1,
            transform: LayerTransform::translate(8.0, 4.0),
        })
        .unwrap();

    // Wait for all 5 composited frames (1 CommitFrame + 3 ScrollBy + 1 SetTransform).
    let mut results = Vec::new();
    for _ in 0..5 {
        let res = compositor
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .expect("expected composited frame result");
        results.push(res);
    }

    assert_eq!(results.len(), 5);
    assert_eq!(results[0].frame_id, 1);
    assert_eq!(
        results[0].surface.premultiplied(),
        expected_commit.premultiplied()
    );
    assert_eq!(results[0].reused_tiles, 0);
    assert_eq!(results[0].rasterized_tiles, 16);

    // Subsequent scroll and transform frames reuse unaffected tiles on the
    // compositor thread.
    for result in &results[1..] {
        assert!(
            result.reused_tiles > 0,
            "expected tile reuse on scroll/transform"
        );
        assert_eq!(result.reused_tiles + result.rasterized_tiles, 16);
    }

    let worker_tid = compositor
        .worker_thread_id()
        .expect("worker thread id recorded");
    assert_ne!(worker_tid, main_tid, "compositor must run off main thread");
    assert_eq!(compositor.scroll_offset(1), Some((0.0, 60.0)));
    assert_eq!(
        compositor.transform(1),
        Some(LayerTransform::translate(8.0, 4.0))
    );

    // Cancel frame 10 and verify a cancelled commit is dropped cleanly.
    compositor
        .send(CompositorCommand::Cancel { frame_id: 10 })
        .unwrap();
    compositor
        .send(CompositorCommand::CommitFrame {
            frame_id: 10,
            page: solid_surface(64, 64, [0, 0, 0, 255]),
            layers: Vec::new(),
            damage: None,
        })
        .unwrap();
    // Explicit shutdown joins the worker thread cleanly.
    compositor.shutdown().unwrap();

    // Also verify Drop shuts down without leaking or hanging.
    {
        let drop_comp = OffMainThreadCompositor::spawn(CompositorThreadConfig::default()).unwrap();
        let _ = drop_comp.try_send(CompositorCommand::Cancel { frame_id: 1 });
    }
}

#[test]
fn threaded_scroller_clamping_overflow_bounds_and_visible_tile_culling() {
    let mut scroller = ThreadedScroller::with_limits(FrameRateTarget::Hz60, 4, 2).unwrap();
    let sticky = StickyConstraints::new(0.0, 100.0, 50.0, 300.0).unwrap();
    let root = ScrollLayer::new(
        1,
        (1024.0, 2048.0),
        (256.0, 512.0),
        (0.0, 0.0),
        Some(sticky),
    )
    .unwrap();
    scroller.add_layer(root, None).unwrap();

    let child = ScrollLayer::new(2, (500.0, 500.0), (500.0, 500.0), (10.0, 10.0), None).unwrap();
    scroller.add_layer(child, Some(1)).unwrap();
    assert_eq!(scroller.parent_of(2), Some(1));
    // Child content == viewport -> initial offset clamped to (0, 0).
    assert_eq!(scroller.layer(2).unwrap().offset, (0.0, 0.0));

    // Depth limit enforcement (max_depth = 2 -> grandchild rejected).
    let grandchild = ScrollLayer::new(3, (100.0, 100.0), (50.0, 50.0), (0.0, 0.0), None).unwrap();
    assert_eq!(
        scroller.add_layer(grandchild, Some(2)),
        Err(ScrollError::DepthLimitExceeded { limit: 2 })
    );

    // Negative delta clamps to 0.
    assert_eq!(scroller.scroll_by(1, -500.0, -999.0).unwrap(), (0.0, 0.0));

    // Extreme finite overflow delta clamps cleanly to max_scroll = (768, 1536).
    assert_eq!(
        scroller.scroll_by(1, f32::MAX, f32::MAX).unwrap(),
        (768.0, 1536.0)
    );
    assert_eq!(
        scroller.scroll_by(1, -f32::MAX, -f32::MAX).unwrap(),
        (0.0, 0.0)
    );

    // Non-finite deltas fail atomically without altering offset.
    scroller.scroll_by(1, 100.0, 200.0).unwrap();
    assert_eq!(
        scroller.scroll_by(1, f32::NAN, 10.0),
        Err(ScrollError::NonFiniteDelta)
    );
    assert_eq!(
        scroller.scroll_by(1, 10.0, f32::INFINITY),
        Err(ScrollError::NonFiniteDelta)
    );
    assert_eq!(scroller.layer(1).unwrap().offset, (100.0, 200.0));

    // Sticky offset resolution at (100, 200) within [0..100] x [50..300].
    assert_eq!(scroller.sticky_offset(1).unwrap(), (100.0, 150.0));

    // Wheel delta + lookahead prediction + momentum step.
    scroller.apply_wheel_delta(1, 20.0, 40.0, 0.016).unwrap();
    let predicted = scroller.predict_offset(1, 16.0).unwrap();
    assert!(predicted.0 > 120.0 && predicted.0 <= 768.0);
    assert!(predicted.1 > 240.0 && predicted.1 <= 1536.0);
    let after_momentum = scroller.step_momentum(1, 0.016, 4.0).unwrap();
    assert!(after_momentum.0 >= 120.0 && after_momentum.1 >= 240.0);

    // Reset offset to exact (256, 512) for visible tile culling verification.
    scroller.scroll_by(1, -f32::MAX, -f32::MAX).unwrap();
    scroller.scroll_by(1, 256.0, 512.0).unwrap();

    // Content 1024x2048 with tile_size 256 -> 4x8 tiles.
    // Viewport 256x512 at (256, 512) covers col [1..2), row [2..4).
    let exact_visible = scroller.visible_tiles(1, 256, 0).unwrap();
    assert_eq!(exact_visible.total_cols, 4);
    assert_eq!(exact_visible.total_rows, 8);
    assert_eq!(exact_visible.col_start, 1);
    assert_eq!(exact_visible.col_end, 2);
    assert_eq!(exact_visible.row_start, 2);
    assert_eq!(exact_visible.row_end, 4);
    assert_eq!(exact_visible.tile_count(), 2);
    assert_eq!(
        exact_visible.coords(),
        vec![TileCoord::new(1, 2), TileCoord::new(1, 3)]
    );

    // With 1-tile prefetch margin: col [0..3), row [1..5) -> 3*4 = 12 tiles.
    let prefetched = scroller.visible_tiles(1, 256, 1).unwrap();
    assert_eq!(prefetched.col_start, 0);
    assert_eq!(prefetched.col_end, 3);
    assert_eq!(prefetched.row_start, 1);
    assert_eq!(prefetched.row_end, 5);
    assert_eq!(prefetched.tile_count(), 12);

    // Huge prefetch margin clamps strictly to [0..4) x [0..8).
    let clamped_prefetch = scroller.visible_tiles(1, 256, u32::MAX).unwrap();
    assert_eq!(clamped_prefetch.col_start, 0);
    assert_eq!(clamped_prefetch.col_end, 4);
    assert_eq!(clamped_prefetch.row_start, 0);
    assert_eq!(clamped_prefetch.row_end, 8);
    assert_eq!(clamped_prefetch.tile_count(), 32);
}

#[test]
fn frame_budget_pacer_accounts_for_60hz_and_120hz_dropped_frames_and_jank() {
    let mut pacer_60 = FrameBudgetPacer::new(FrameRateTarget::Hz60);
    assert_eq!(pacer_60.budget_us(), 16_667);

    // Exact budget boundary is on-time (0 missed frames).
    let on_time = pacer_60.record_frame(16_667);
    assert!(on_time.on_time);
    assert_eq!(on_time.missed_frames, 0);
    assert_eq!(on_time.slack_us, 0);

    // 1 us over budget misses 1 vsync interval.
    let slight_jank = pacer_60.record_frame(16_668);
    assert!(!slight_jank.on_time);
    assert_eq!(slight_jank.missed_frames, 1);

    // 40_000 us at 16_667 us budget misses 2 vsync intervals.
    let heavy_jank = pacer_60.record_frame(40_000);
    assert!(!heavy_jank.on_time);
    assert_eq!(heavy_jank.missed_frames, 2);

    let fast = pacer_60.record_frame(4_000);
    assert!(fast.on_time);
    assert_eq!(fast.slack_us, 12_667);

    let metrics = pacer_60.metrics();
    assert_eq!(metrics.total_frames, 4);
    assert_eq!(metrics.jank_frames, 2);
    assert_eq!(metrics.dropped_frames, 3);
    assert_eq!(metrics.max_frame_time_us, 40_000);
    assert!((metrics.jank_ratio - 0.5).abs() < f64::EPSILON);
    assert!(metrics.p95_frame_time_us >= 16_668);

    // 120 Hz target (8_333 us).
    let mut pacer_120 = FrameBudgetPacer::new(FrameRateTarget::Hz120);
    assert_eq!(pacer_120.budget_us(), 8_333);
    assert!(pacer_120.record_frame(8_000).on_time);
    let miss_120 = pacer_120.record_frame(25_000);
    assert!(!miss_120.on_time);
    assert_eq!(miss_120.missed_frames, 3);
    assert_eq!(pacer_120.dropped_frames(), 3);

    pacer_120.reset();
    assert_eq!(pacer_120.total_frames(), 0);
    assert_eq!(pacer_120.dropped_frames(), 0);
    assert_eq!(pacer_120.metrics().jank_ratio, 0.0);
}
