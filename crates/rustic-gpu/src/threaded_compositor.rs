//! M12 GPU tile rasterization, off-main-thread compositing, and threaded
//! scrolling (`perf.raster`, PERF-08).
//!
//! This module builds three deterministic, strictly bounded subsystems on top
//! of [`rustic_raster::Surface`] and [`crate::Layer`]:
//!
//! 1. [`GpuTileRasterizer`] and [`TileCache`]: splits a frame into fixed-size
//!    tiles (default `256×256`), hashes each tile's inputs, reuses unchanged
//!    tiles via a memory-bounded LRU cache, generates deterministic WGSL
//!    compute commands (`SolidFill`, `TileBlit`, `ClipComposite`), and executes
//!    a CPU reference path that is **byte-exact identical** to
//!    [`rustic_raster::Surface::add_frame`].
//! 2. [`OffMainThreadCompositor`]: runs tile rasterization, scroll updates, and
//!    layer transforms on a dedicated worker thread behind bounded typed
//!    channels, with cooperative cancellation and leak-free shutdown on drop.
//! 3. [`ThreadedScroller`] and [`FrameBudgetPacer`]: maintains a bounded scroll
//!    layer tree with deterministic `[0, max_scroll]` clamping, sticky
//!    constraints, off-main-thread wheel/momentum updates, visible tile culling
//!    with prefetch margin, and 60 Hz / 120 Hz frame-budget pacing metrics.

use std::collections::HashMap;
use std::fmt;
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use rustic_raster::{DeviceRect, RasterLimits, Surface};

use crate::Layer;

/// Default tile edge length in device pixels (`256×256`).
pub const DEFAULT_TILE_SIZE: u32 = 256;

/// Default maximum number of tiles permitted in a single frame.
pub const DEFAULT_MAX_TILES_PER_FRAME: usize = 4_096;

/// Default maximum number of cached tiles retained in [`TileCache`].
pub const DEFAULT_MAX_CACHE_TILES: usize = 4_096;

/// Default maximum memory budget in bytes for tiled rasterization and caching
/// (128 MiB).
pub const DEFAULT_MAX_MEMORY_BYTES: usize = 128 * 1024 * 1024;

/// Default bounded capacity of the compositor command queue.
pub const DEFAULT_COMMAND_QUEUE_CAPACITY: usize = 64;

/// Default bounded capacity of the compositor result queue.
pub const DEFAULT_RESULT_QUEUE_CAPACITY: usize = 64;

/// Default maximum number of scroll layers in [`ThreadedScroller`].
pub const DEFAULT_MAX_SCROLL_LAYERS: usize = 256;

/// Default maximum nesting depth of the scroll-layer tree.
pub const DEFAULT_MAX_SCROLL_DEPTH: usize = 32;

/// Default maximum number of tracked compositor layer transforms.
pub const DEFAULT_MAX_TRANSFORMS: usize = 256;

/// Sliding window size for [`FrameBudgetPacer`] percentile and average metrics.
const PACER_WINDOW_SIZE: usize = 128;

/// FNV-1a 128-bit offset basis.
const FNV1A_128_OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;

/// FNV-1a 128-bit prime.
const FNV1A_128_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

/// WGSL compute kernel for solid-filling a clipped sub-rectangle of a tile.
pub const TILE_SOLID_FILL_WGSL: &str = r"
struct SolidFillParams {
    tile_width: u32,
    tile_height: u32,
    rect_x: u32,
    rect_y: u32,
    rect_w: u32,
    rect_h: u32,
    packed_rgba: u32,
    pad: u32,
}

@group(0) @binding(0) var<storage, read_write> tile: array<u32>;
@group(0) @binding(1) var<uniform> params: SolidFillParams;

@compute @workgroup_size(8, 8)
fn tile_solid_fill(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= params.rect_w || id.y >= params.rect_h) {
        return;
    }
    let dx = params.rect_x + id.x;
    let dy = params.rect_y + id.y;
    if (dx >= params.tile_width || dy >= params.tile_height) {
        return;
    }
    tile[dy * params.tile_width + dx] = params.packed_rgba;
}
";

/// WGSL compute kernel for blitting a page sub-rectangle into a tile buffer.
pub const TILE_BLIT_WGSL: &str = r"
struct TileBlitParams {
    page_width: u32,
    tile_width: u32,
    src_x: u32,
    src_y: u32,
    dst_x: u32,
    dst_y: u32,
    width: u32,
    height: u32,
}

@group(0) @binding(0) var<storage, read> page: array<u32>;
@group(0) @binding(1) var<storage, read_write> tile: array<u32>;
@group(0) @binding(2) var<uniform> params: TileBlitParams;

@compute @workgroup_size(8, 8)
fn tile_blit(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= params.width || id.y >= params.height) {
        return;
    }
    let src_idx = (params.src_y + id.y) * params.page_width + (params.src_x + id.x);
    let dst_idx = (params.dst_y + id.y) * params.tile_width + (params.dst_x + id.x);
    tile[dst_idx] = page[src_idx];
}
";

/// WGSL compute kernel for clipped per-tile layer compositing using the exact
/// integer arithmetic of [`Surface::add_frame`].
pub const TILE_CLIP_COMPOSITE_WGSL: &str = r"
struct TileCompositeParams {
    tile_width: u32,
    tile_origin_x: u32,
    tile_origin_y: u32,
    clip_x: u32,
    clip_y: u32,
    clip_w: u32,
    clip_h: u32,
    layer_x: u32,
    layer_y: u32,
    layer_w: u32,
    frame_w: u32,
    frame_h: u32,
}

@group(0) @binding(0) var<storage, read_write> tile: array<u32>;
@group(0) @binding(1) var<storage, read> frame: array<u32>;
@group(0) @binding(2) var<storage, read> coverage: array<u32>;
@group(0) @binding(3) var<uniform> params: TileCompositeParams;

@compute @workgroup_size(8, 8)
fn tile_clip_composite(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= params.clip_w || id.y >= params.clip_h) {
        return;
    }
    let px = params.clip_x + id.x;
    let py = params.clip_y + id.y;
    let row = py - params.layer_y;
    let col = px - params.layer_x;
    let cov_idx = row * params.layer_w + col;
    let weight = (coverage[cov_idx / 4u] >> ((cov_idx % 4u) * 8u)) & 255u;
    if (weight == 0u) {
        return;
    }
    let src_row = min(row, params.frame_h - 1u);
    let src_col = min(col, params.frame_w - 1u);
    let source = frame[src_row * params.frame_w + src_col];
    let tx = px - params.tile_origin_x;
    let ty = py - params.tile_origin_y;
    let dst = ty * params.tile_width + tx;
    let before = tile[dst];
    let alpha = before >> 24u;
    var after = before & 0xff000000u;
    for (var ch = 0u; ch < 3u; ch = ch + 1u) {
        let shift = ch * 8u;
        let added = (weight * ((source >> shift) & 255u) + 127u) / 255u;
        after = after | (min(((before >> shift) & 255u) + added, alpha) << shift);
    }
    tile[dst] = after;
}
";

/// Deterministic 128-bit content hash for a tile's inputs.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TileHash(pub u128);

impl TileHash {
    /// Returns the lower 64 bits of the hash.
    pub const fn low64(self) -> u64 {
        self.0 as u64
    }
}

/// Streaming FNV-1a 128-bit hasher for deterministic tile keys.
struct Fnv128(u128);

impl Fnv128 {
    const fn new() -> Self {
        Self(FNV1A_128_OFFSET)
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= u128::from(byte);
            self.0 = self.0.wrapping_mul(FNV1A_128_PRIME);
        }
    }

    fn write_u32(&mut self, value: u32) {
        self.write_bytes(&value.to_le_bytes());
    }

    fn write_usize(&mut self, value: usize) {
        self.write_bytes(&(value as u64).to_le_bytes());
    }

    const fn finish(self) -> TileHash {
        TileHash(self.0)
    }
}

/// A pixel-aligned rectangle used for tile clipping and damage tracking.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct DamageRect {
    /// Left edge in device pixels.
    pub x: u32,
    /// Top edge in device pixels.
    pub y: u32,
    /// Width in device pixels.
    pub width: u32,
    /// Height in device pixels.
    pub height: u32,
}

impl DamageRect {
    /// Creates a new damage rectangle.
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Converts a [`DeviceRect`] into a [`DamageRect`].
    pub const fn from_device_rect(rect: DeviceRect) -> Self {
        Self {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        }
    }

    /// Whether the rectangle covers zero pixels.
    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Right edge (`x + width`) using checked arithmetic.
    pub const fn right(self) -> Option<u32> {
        self.x.checked_add(self.width)
    }

    /// Bottom edge (`y + height`) using checked arithmetic.
    pub const fn bottom(self) -> Option<u32> {
        self.y.checked_add(self.height)
    }

    /// Pixel area (`width * height`) using checked `u64` arithmetic.
    pub const fn area(self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    /// Returns the intersection of `self` and `other`, or `None` if disjoint,
    /// empty, or overflowing.
    pub fn intersect(self, other: Self) -> Option<Self> {
        if self.is_empty() || other.is_empty() {
            return None;
        }
        let r1 = self.right()?;
        let b1 = self.bottom()?;
        let r2 = other.right()?;
        let b2 = other.bottom()?;
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = r1.min(r2);
        let y1 = b1.min(b2);
        if x0 < x1 && y0 < y1 {
            Some(Self {
                x: x0,
                y: y0,
                width: x1 - x0,
                height: y1 - y0,
            })
        } else {
            None
        }
    }

    /// Whether `self` and `other` overlap on at least one pixel.
    pub fn intersects(self, other: Self) -> bool {
        self.intersect(other).is_some()
    }
}

/// Grid coordinate of a tile within a surface.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Ord, PartialOrd)]
pub struct TileCoord {
    /// Zero-based tile column index.
    pub col: u32,
    /// Zero-based tile row index.
    pub row: u32,
}

impl TileCoord {
    /// Creates a tile grid coordinate.
    pub const fn new(col: u32, row: u32) -> Self {
        Self { col, row }
    }
}

/// Configuration and strict resource budgets for [`GpuTileRasterizer`].
#[derive(Clone, Copy, Debug)]
pub struct TileConfig {
    /// Tile edge length in device pixels (default `256`).
    pub tile_size: u32,
    /// Maximum number of tiles a single frame may decompose into.
    pub max_tiles_per_frame: usize,
    /// Maximum number of tiles retained in [`TileCache`].
    pub max_cache_tiles: usize,
    /// Maximum byte budget for frame tile allocation and [`TileCache`] storage.
    pub max_memory_bytes: usize,
    /// Surface limits forwarded to [`Surface::from_premultiplied`].
    pub raster_limits: RasterLimits,
}

impl Default for TileConfig {
    fn default() -> Self {
        Self {
            tile_size: DEFAULT_TILE_SIZE,
            max_tiles_per_frame: DEFAULT_MAX_TILES_PER_FRAME,
            max_cache_tiles: DEFAULT_MAX_CACHE_TILES,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
            raster_limits: RasterLimits::default(),
        }
    }
}

impl TileConfig {
    /// Validates all configuration bounds before creating a rasterizer or cache.
    pub fn validate(&self) -> Result<(), TileError> {
        if self.tile_size == 0 {
            return Err(TileError::InvalidConfig("tile_size must be non-zero"));
        }
        if self.max_tiles_per_frame == 0 {
            return Err(TileError::InvalidConfig(
                "max_tiles_per_frame must be non-zero",
            ));
        }
        if self.max_cache_tiles == 0 {
            return Err(TileError::InvalidConfig("max_cache_tiles must be non-zero"));
        }
        if self.max_memory_bytes < 4 {
            return Err(TileError::InvalidConfig(
                "max_memory_bytes must hold at least one RGBA pixel",
            ));
        }
        Ok(())
    }
}

/// Atomic error returned by [`GpuTileRasterizer`] or [`TileCache`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TileError {
    /// Invalid configuration parameter.
    InvalidConfig(&'static str),
    /// A layer rectangle leaves the page or its coverage length is wrong.
    InvalidLayer,
    /// Checked arithmetic overflow while computing tile or memory bounds.
    ArithmeticOverflow,
    /// Frame tile count exceeded [`TileConfig::max_tiles_per_frame`].
    TileLimitExceeded {
        /// Tiles required by the frame.
        required: usize,
        /// Configured maximum tiles allowed.
        limit: usize,
    },
    /// Byte requirement exceeded [`TileConfig::max_memory_bytes`].
    MemoryBudgetExceeded {
        /// Bytes required by the operation.
        required: usize,
        /// Configured maximum bytes allowed.
        limit: usize,
    },
    /// Reassembled surface failed premultiplied RGBA validation or raster limits.
    SurfaceRejected,
}

impl fmt::Display for TileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid tile configuration: {msg}"),
            Self::InvalidLayer => {
                f.write_str("layer does not fit page or coverage length mismatches")
            }
            Self::ArithmeticOverflow => {
                f.write_str("checked arithmetic overflow in tile rasterizer")
            }
            Self::TileLimitExceeded { required, limit } => {
                write!(
                    f,
                    "frame requires {required} tiles, exceeding limit {limit}"
                )
            }
            Self::MemoryBudgetExceeded { required, limit } => {
                write!(
                    f,
                    "operation requires {required} bytes, exceeding memory budget {limit}"
                )
            }
            Self::SurfaceRejected => f.write_str("reassembled surface failed validation"),
        }
    }
}

impl std::error::Error for TileError {}

/// A deterministic GPU command emitted for a single dirty tile.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TileCommand {
    /// Fills a clipped sub-rectangle of a tile with a uniform premultiplied RGBA pixel.
    SolidFill {
        /// Destination tile coordinate.
        tile: TileCoord,
        /// Sub-rectangle in tile-local pixels.
        rect: DamageRect,
        /// Premultiplied RGBA8 pixel value.
        rgba: [u8; 4],
    },
    /// Blits a sub-rectangle of the base page into a tile buffer.
    TileBlit {
        /// Destination tile coordinate.
        tile: TileCoord,
        /// Source rectangle in page pixels.
        src_rect: DamageRect,
        /// Destination origin in tile-local pixels.
        dst_origin: (u32, u32),
    },
    /// Composites a clipped layer intersection into the tile using exact
    /// [`Surface::add_frame`] integer arithmetic.
    ClipComposite {
        /// Destination tile coordinate.
        tile: TileCoord,
        /// Index of the layer in the submitted layer slice.
        layer_index: usize,
        /// Intersection rectangle in page pixels.
        clip_rect: DamageRect,
        /// Full layer destination rectangle in page pixels.
        layer_rect: DamageRect,
        /// Source frame dimensions `(width, height)`.
        frame_size: (u32, u32),
    },
}

/// Deterministic WGSL compute dispatch descriptor corresponding to a [`TileCommand`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WgslDispatch {
    /// WGSL compute entry point name.
    pub entry_point: &'static str,
    /// Workgroup counts `(x, y, z)` for `@workgroup_size(8, 8)`.
    pub workgroups: (u32, u32, u32),
    /// Target tile coordinate.
    pub tile: TileCoord,
    /// Packed uniform words matching the kernel's parameter struct.
    pub uniform_words: [u32; 12],
}

/// Deterministic command and WGSL dispatch batch produced for a frame.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TileCommandBatch {
    /// High-level tile commands in execution order.
    pub commands: Vec<TileCommand>,
    /// Corresponding WGSL compute dispatches in execution order.
    pub dispatches: Vec<WgslDispatch>,
}

impl TileCommandBatch {
    /// Emits a deterministic WGSL module string containing all referenced tile
    /// compute kernels and a structured header comment of dispatch counts.
    pub fn generate_wgsl_source(&self) -> String {
        let mut uses_solid = false;
        let mut uses_blit = false;
        let mut uses_composite = false;
        for cmd in &self.commands {
            match cmd {
                TileCommand::SolidFill { .. } => uses_solid = true,
                TileCommand::TileBlit { .. } => uses_blit = true,
                TileCommand::ClipComposite { .. } => uses_composite = true,
            }
        }
        let mut out = format!(
            "// Rustic deterministic GPU tile raster batch: {} commands, {} dispatches\n",
            self.commands.len(),
            self.dispatches.len()
        );
        if uses_solid {
            out.push_str(TILE_SOLID_FILL_WGSL);
        }
        if uses_blit {
            out.push_str(TILE_BLIT_WGSL);
        }
        if uses_composite {
            out.push_str(TILE_CLIP_COMPOSITE_WGSL);
        }
        out
    }
}

/// One cached rasterized tile stored inside [`TileCache`].
#[derive(Clone, Debug)]
struct CachedTile {
    width: u32,
    height: u32,
    content_hash: TileHash,
    pixels: Vec<u8>,
    last_used: u64,
}

/// Memory- and count-bounded LRU cache of rasterized tiles.
#[derive(Clone, Debug)]
pub struct TileCache {
    max_tiles: usize,
    max_memory_bytes: usize,
    used_bytes: usize,
    access_clock: u64,
    evictions: u64,
    entries: HashMap<TileCoord, CachedTile>,
}

impl TileCache {
    /// Creates a new bounded LRU tile cache.
    pub fn new(max_tiles: usize, max_memory_bytes: usize) -> Result<Self, TileError> {
        if max_tiles == 0 {
            return Err(TileError::InvalidConfig("max_tiles must be non-zero"));
        }
        if max_memory_bytes < 4 {
            return Err(TileError::InvalidConfig(
                "max_memory_bytes must hold at least one RGBA pixel",
            ));
        }
        Ok(Self {
            max_tiles,
            max_memory_bytes,
            used_bytes: 0,
            access_clock: 0,
            evictions: 0,
            entries: HashMap::new(),
        })
    }

    /// Number of tiles currently stored in the cache.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the cache currently holds zero tiles.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Total pixel bytes currently resident in the cache.
    pub const fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    /// Maximum number of tiles this cache may hold.
    pub const fn max_tiles(&self) -> usize {
        self.max_tiles
    }

    /// Maximum pixel byte budget of this cache.
    pub const fn max_memory_bytes(&self) -> usize {
        self.max_memory_bytes
    }

    /// Cumulative number of LRU evictions performed.
    pub const fn evictions(&self) -> u64 {
        self.evictions
    }

    /// Removes all cached tiles and resets byte accounting.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.used_bytes = 0;
    }

    fn next_tick(&mut self) -> u64 {
        self.access_clock = self.access_clock.wrapping_add(1);
        self.access_clock
    }

    /// Looks up a cached tile matching `(coord, width, height, content_hash)`
    /// and updates its LRU recency tick on hit.
    pub fn get_matching(
        &mut self,
        coord: TileCoord,
        width: u32,
        height: u32,
        content_hash: TileHash,
    ) -> Option<&[u8]> {
        let matches = match self.entries.get(&coord) {
            Some(entry) => {
                entry.width == width && entry.height == height && entry.content_hash == content_hash
            }
            None => false,
        };
        if !matches {
            return None;
        }
        let tick = self.next_tick();
        if let Some(entry) = self.entries.get_mut(&coord) {
            entry.last_used = tick;
            Some(&entry.pixels)
        } else {
            None
        }
    }

    /// Looks up a cached tile by coordinate and dimensions when the caller's
    /// explicit damage list certifies the tile is clean.
    pub fn get_clean(&mut self, coord: TileCoord, width: u32, height: u32) -> Option<&[u8]> {
        let matches = match self.entries.get(&coord) {
            Some(entry) => entry.width == width && entry.height == height,
            None => false,
        };
        if !matches {
            return None;
        }
        let tick = self.next_tick();
        if let Some(entry) = self.entries.get_mut(&coord) {
            entry.last_used = tick;
            Some(&entry.pixels)
        } else {
            None
        }
    }

    /// Inserts or replaces a tile in the cache, evicting least-recently-used
    /// entries as needed to stay strictly within `max_tiles` and
    /// `max_memory_bytes`.
    pub fn insert(
        &mut self,
        coord: TileCoord,
        width: u32,
        height: u32,
        content_hash: TileHash,
        pixels: Vec<u8>,
    ) -> Result<(), TileError> {
        let expected_bytes = checked_pixel_bytes(width, height)?;
        if pixels.len() != expected_bytes {
            return Err(TileError::SurfaceRejected);
        }
        if expected_bytes > self.max_memory_bytes {
            return Err(TileError::MemoryBudgetExceeded {
                required: expected_bytes,
                limit: self.max_memory_bytes,
            });
        }
        if let Some(old) = self.entries.remove(&coord) {
            self.used_bytes = self.used_bytes.saturating_sub(old.pixels.len());
        }
        while self.entries.len() >= self.max_tiles
            || self
                .used_bytes
                .checked_add(expected_bytes)
                .is_none_or(|total| total > self.max_memory_bytes)
        {
            if !self.evict_lru() {
                return Err(TileError::MemoryBudgetExceeded {
                    required: expected_bytes,
                    limit: self.max_memory_bytes,
                });
            }
        }
        let tick = self.next_tick();
        self.used_bytes = self
            .used_bytes
            .checked_add(expected_bytes)
            .ok_or(TileError::ArithmeticOverflow)?;
        self.entries.insert(
            coord,
            CachedTile {
                width,
                height,
                content_hash,
                pixels,
                last_used: tick,
            },
        );
        Ok(())
    }

    /// Evicts the least-recently-used tile deterministically (breaking ties by
    /// smallest [`TileCoord`]).
    fn evict_lru(&mut self) -> bool {
        let victim = self
            .entries
            .iter()
            .min_by_key(|(coord, entry)| (entry.last_used, **coord))
            .map(|(coord, _)| *coord);
        if let Some(coord) = victim {
            if let Some(removed) = self.entries.remove(&coord) {
                self.used_bytes = self.used_bytes.saturating_sub(removed.pixels.len());
                self.evictions = self.evictions.saturating_add(1);
                return true;
            }
        }
        false
    }
}

/// Result and telemetry returned by [`GpuTileRasterizer::rasterize_frame`].
#[derive(Clone, Debug)]
pub struct TileRasterOutput {
    /// Final composited premultiplied RGBA8 surface.
    pub surface: Surface,
    /// Total tiles in the surface grid (`cols * rows`).
    pub total_tiles: usize,
    /// Number of tiles reused directly from [`TileCache`].
    pub reused_tiles: usize,
    /// Number of tiles freshly rasterized this frame.
    pub rasterized_tiles: usize,
    /// Tile cache eviction delta caused during this frame.
    pub frame_evictions: u64,
    /// Deterministic GPU tile commands and WGSL dispatches emitted for dirty tiles.
    pub command_batch: TileCommandBatch,
}

/// Bounded tiled GPU rasterizer with LRU tile reuse and byte-exact CPU
/// reference execution.
#[derive(Clone, Debug)]
pub struct GpuTileRasterizer {
    config: TileConfig,
    cache: TileCache,
    last_surface_size: Option<(u32, u32)>,
}

impl GpuTileRasterizer {
    /// Creates a new tiled rasterizer after validating every budget.
    pub fn new(config: TileConfig) -> Result<Self, TileError> {
        config.validate()?;
        let cache = TileCache::new(config.max_cache_tiles, config.max_memory_bytes)?;
        Ok(Self {
            config,
            cache,
            last_surface_size: None,
        })
    }

    /// Active tile configuration.
    pub const fn config(&self) -> &TileConfig {
        &self.config
    }

    /// Read-only view of the underlying [`TileCache`].
    pub const fn cache(&self) -> &TileCache {
        &self.cache
    }

    /// Clears all cached tiles.
    pub fn clear_cache(&mut self) {
        self.cache.clear();
        self.last_surface_size = None;
    }

    /// Splits `page` and `layers` into bounded tiles, reuses clean or
    /// hash-unchanged tiles from [`TileCache`], generates deterministic WGSL
    /// tile commands for dirty tiles, and composites them identically to
    /// [`Surface::add_frame`].
    ///
    /// Validation and budget checks run atomically before mutating the cache.
    pub fn rasterize_frame(
        &mut self,
        page: &Surface,
        layers: &[Layer<'_>],
        damage: Option<&[DamageRect]>,
    ) -> Result<TileRasterOutput, TileError> {
        validate_layers(page, layers)?;
        let width = page.width();
        let height = page.height();
        let frame_bytes = checked_pixel_bytes(width, height)?;
        if frame_bytes > self.config.max_memory_bytes {
            return Err(TileError::MemoryBudgetExceeded {
                required: frame_bytes,
                limit: self.config.max_memory_bytes,
            });
        }
        let tile_size = self.config.tile_size;
        let cols = width.div_ceil(tile_size);
        let rows = height.div_ceil(tile_size);
        let total_tiles = usize::try_from(cols)
            .ok()
            .and_then(|c| usize::try_from(rows).ok().and_then(|r| c.checked_mul(r)))
            .ok_or(TileError::ArithmeticOverflow)?;
        if total_tiles > self.config.max_tiles_per_frame {
            return Err(TileError::TileLimitExceeded {
                required: total_tiles,
                limit: self.config.max_tiles_per_frame,
            });
        }

        // If surface dimensions changed, old cached tiles are invalid.
        if self.last_surface_size != Some((width, height)) {
            self.cache.clear();
            self.last_surface_size = Some((width, height));
        }

        let evictions_before = self.cache.evictions();
        let mut output_pixels = vec![0u8; frame_bytes];
        let mut reused_tiles = 0usize;
        let mut rasterized_tiles = 0usize;
        let mut command_batch = TileCommandBatch::default();

        for row in 0..rows {
            let ty = row
                .checked_mul(tile_size)
                .ok_or(TileError::ArithmeticOverflow)?;
            let th = tile_size.min(height - ty);
            for col in 0..cols {
                let tx = col
                    .checked_mul(tile_size)
                    .ok_or(TileError::ArithmeticOverflow)?;
                let tw = tile_size.min(width - tx);
                let coord = TileCoord::new(col, row);
                let tile_rect = DamageRect::new(tx, ty, tw, th);

                // Fast path: caller provided explicit damage rects and this
                // tile does not overlap any damaged area.
                let outside_damage = match damage {
                    Some(rects) => !rects.iter().any(|r| r.intersects(tile_rect)),
                    None => false,
                };
                if outside_damage {
                    if let Some(cached) = self.cache.get_clean(coord, tw, th) {
                        copy_tile_to_surface(cached, &mut output_pixels, width, tile_rect);
                        reused_tiles += 1;
                        continue;
                    }
                }

                // Content-hash lookup guarantees reuse on unchanged tiles even
                // without explicit damage rects or on no-op damage.
                let content_hash = hash_tile_inputs(page, layers, tile_rect);
                if let Some(cached) = self.cache.get_matching(coord, tw, th, content_hash) {
                    copy_tile_to_surface(cached, &mut output_pixels, width, tile_rect);
                    reused_tiles += 1;
                    continue;
                }

                // Dirty tile: emit deterministic GPU tile commands and execute
                // the byte-exact CPU reference path.
                let tile_pixels =
                    rasterize_single_tile(page, layers, coord, tile_rect, &mut command_batch)?;
                copy_tile_to_surface(&tile_pixels, &mut output_pixels, width, tile_rect);
                self.cache
                    .insert(coord, tw, th, content_hash, tile_pixels)?;
                rasterized_tiles += 1;
            }
        }

        let surface =
            Surface::from_premultiplied(width, height, output_pixels, self.config.raster_limits)
                .ok_or(TileError::SurfaceRejected)?;
        let frame_evictions = self.cache.evictions().saturating_sub(evictions_before);

        Ok(TileRasterOutput {
            surface,
            total_tiles,
            reused_tiles,
            rasterized_tiles,
            frame_evictions,
            command_batch,
        })
    }
}

/// Checked RGBA8 byte count (`width * height * 4`).
fn checked_pixel_bytes(width: u32, height: u32) -> Result<usize, TileError> {
    let w = usize::try_from(width).map_err(|_| TileError::ArithmeticOverflow)?;
    let h = usize::try_from(height).map_err(|_| TileError::ArithmeticOverflow)?;
    w.checked_mul(h)
        .and_then(|px| px.checked_mul(4))
        .ok_or(TileError::ArithmeticOverflow)
}

/// Validates every layer rectangle and coverage buffer identically to
/// [`Surface::add_frame`] and [`crate::Compositor::composite`].
fn validate_layers(page: &Surface, layers: &[Layer<'_>]) -> Result<(), TileError> {
    let fits = |start: u32, extent: u32, limit: u32| {
        start.checked_add(extent).is_some_and(|end| end <= limit)
    };
    for layer in layers {
        let (x, y, w, h) = layer.rect;
        let expected_coverage = usize::try_from(u64::from(w) * u64::from(h))
            .map_err(|_| TileError::ArithmeticOverflow)?;
        if !fits(x, w, page.width())
            || !fits(y, h, page.height())
            || layer.coverage.len() != expected_coverage
        {
            return Err(TileError::InvalidLayer);
        }
    }
    Ok(())
}

/// Computes a deterministic 128-bit content hash for every pixel and layer
/// input affecting `tile_rect`.
fn hash_tile_inputs(page: &Surface, layers: &[Layer<'_>], tile_rect: DamageRect) -> TileHash {
    let mut hasher = Fnv128::new();
    hasher.write_u32(tile_rect.x);
    hasher.write_u32(tile_rect.y);
    hasher.write_u32(tile_rect.width);
    hasher.write_u32(tile_rect.height);

    let page_w = page.width() as usize;
    let page_px = page.premultiplied();
    let tw = tile_rect.width as usize;
    let tx = tile_rect.x as usize;
    for row in 0..tile_rect.height as usize {
        let py = tile_rect.y as usize + row;
        let start = (py * page_w + tx) * 4;
        let end = start + tw * 4;
        hasher.write_bytes(&page_px[start..end]);
    }

    for (layer_idx, layer) in layers.iter().enumerate() {
        let (lx, ly, lw, lh) = layer.rect;
        if lw == 0 || lh == 0 || layer.frame.width() == 0 || layer.frame.height() == 0 {
            continue;
        }
        let layer_rect = DamageRect::new(lx, ly, lw, lh);
        let clip = match tile_rect.intersect(layer_rect) {
            Some(c) => c,
            None => continue,
        };
        hasher.write_usize(layer_idx);
        hasher.write_u32(clip.x);
        hasher.write_u32(clip.y);
        hasher.write_u32(clip.width);
        hasher.write_u32(clip.height);

        let fw = layer.frame.width();
        let fh = layer.frame.height();
        let frame_px = layer.frame.premultiplied();
        let col_start = clip.x - lx;
        let col_end = col_start + clip.width;
        let non_clamped_end = col_end.min(fw);

        for py in clip.y..(clip.y + clip.height) {
            let row = py - ly;
            let cov_row_start = (row as usize) * (lw as usize) + (col_start as usize);
            let cov_row_end = cov_row_start + (clip.width as usize);
            hasher.write_bytes(&layer.coverage[cov_row_start..cov_row_end]);

            let src_row = row.min(fh - 1) as usize;
            if col_start < non_clamped_end {
                let s0 = (src_row * fw as usize + col_start as usize) * 4;
                let s1 = (src_row * fw as usize + non_clamped_end as usize) * 4;
                hasher.write_bytes(&frame_px[s0..s1]);
            }
            if col_end > fw {
                let edge_idx = (src_row * fw as usize + (fw - 1) as usize) * 4;
                hasher.write_bytes(&frame_px[edge_idx..edge_idx + 4]);
                let repeat = col_end - col_start.max(fw);
                hasher.write_u32(repeat);
            }
        }
    }

    hasher.finish()
}

/// Checks whether the base page sub-rectangle `tile_rect` consists of one
/// uniform premultiplied RGBA pixel.
fn uniform_base_pixel(page: &Surface, tile_rect: DamageRect) -> Option<[u8; 4]> {
    if tile_rect.is_empty() {
        return None;
    }
    let page_w = page.width() as usize;
    let page_px = page.premultiplied();
    let first_idx = (tile_rect.y as usize * page_w + tile_rect.x as usize) * 4;
    let first = [
        page_px[first_idx],
        page_px[first_idx + 1],
        page_px[first_idx + 2],
        page_px[first_idx + 3],
    ];
    let tw = tile_rect.width as usize;
    let tx = tile_rect.x as usize;
    for row in 0..tile_rect.height as usize {
        let py = tile_rect.y as usize + row;
        let row_start = (py * page_w + tx) * 4;
        let row_slice = &page_px[row_start..row_start + tw * 4];
        for px in row_slice.chunks_exact(4) {
            if px != first {
                return None;
            }
        }
    }
    Some(first)
}

/// Emits deterministic GPU tile commands and executes the byte-exact CPU
/// reference path for one tile.
fn rasterize_single_tile(
    page: &Surface,
    layers: &[Layer<'_>],
    coord: TileCoord,
    tile_rect: DamageRect,
    batch: &mut TileCommandBatch,
) -> Result<Vec<u8>, TileError> {
    let tile_bytes = checked_pixel_bytes(tile_rect.width, tile_rect.height)?;
    let mut tile_pixels = vec![0u8; tile_bytes];
    let tw = tile_rect.width;
    let th = tile_rect.height;

    if let Some(rgba) = uniform_base_pixel(page, tile_rect) {
        let local_rect = DamageRect::new(0, 0, tw, th);
        batch.commands.push(TileCommand::SolidFill {
            tile: coord,
            rect: local_rect,
            rgba,
        });
        batch.dispatches.push(WgslDispatch {
            entry_point: "tile_solid_fill",
            workgroups: (tw.div_ceil(8), th.div_ceil(8), 1),
            tile: coord,
            uniform_words: [
                tw,
                th,
                0,
                0,
                tw,
                th,
                u32::from_le_bytes(rgba),
                0,
                0,
                0,
                0,
                0,
            ],
        });
        for px in tile_pixels.chunks_exact_mut(4) {
            px.copy_from_slice(&rgba);
        }
    } else {
        batch.commands.push(TileCommand::TileBlit {
            tile: coord,
            src_rect: tile_rect,
            dst_origin: (0, 0),
        });
        batch.dispatches.push(WgslDispatch {
            entry_point: "tile_blit",
            workgroups: (tw.div_ceil(8), th.div_ceil(8), 1),
            tile: coord,
            uniform_words: [
                page.width(),
                tw,
                tile_rect.x,
                tile_rect.y,
                0,
                0,
                tw,
                th,
                0,
                0,
                0,
                0,
            ],
        });
        let page_w = page.width() as usize;
        let page_px = page.premultiplied();
        let row_bytes = tw as usize * 4;
        for row in 0..th as usize {
            let py = tile_rect.y as usize + row;
            let src_start = (py * page_w + tile_rect.x as usize) * 4;
            let dst_start = row * row_bytes;
            tile_pixels[dst_start..dst_start + row_bytes]
                .copy_from_slice(&page_px[src_start..src_start + row_bytes]);
        }
    }

    for (layer_index, layer) in layers.iter().enumerate() {
        let (lx, ly, lw, lh) = layer.rect;
        if lw == 0 || lh == 0 || layer.frame.width() == 0 || layer.frame.height() == 0 {
            continue;
        }
        let layer_rect = DamageRect::new(lx, ly, lw, lh);
        let clip = match tile_rect.intersect(layer_rect) {
            Some(c) => c,
            None => continue,
        };
        let fw = layer.frame.width();
        let fh = layer.frame.height();
        batch.commands.push(TileCommand::ClipComposite {
            tile: coord,
            layer_index,
            clip_rect: clip,
            layer_rect,
            frame_size: (fw, fh),
        });
        batch.dispatches.push(WgslDispatch {
            entry_point: "tile_clip_composite",
            workgroups: (clip.width.div_ceil(8), clip.height.div_ceil(8), 1),
            tile: coord,
            uniform_words: [
                tw,
                tile_rect.x,
                tile_rect.y,
                clip.x,
                clip.y,
                clip.width,
                clip.height,
                lx,
                ly,
                lw,
                fw,
                fh,
            ],
        });

        let frame_px = layer.frame.premultiplied();
        for py in clip.y..(clip.y + clip.height) {
            let row = py - ly;
            let source_row = row.min(fh - 1) as usize;
            let ty_local = (py - tile_rect.y) as usize;
            for px in clip.x..(clip.x + clip.width) {
                let column = px - lx;
                let weight = u32::from(layer.coverage[(row * lw + column) as usize]);
                if weight == 0 {
                    continue;
                }
                let source_col = column.min(fw - 1) as usize;
                let source = (source_row * fw as usize + source_col) * 4;
                let tx_local = (px - tile_rect.x) as usize;
                let target = (ty_local * tw as usize + tx_local) * 4;
                let alpha = u32::from(tile_pixels[target + 3]);
                for channel in 0..3 {
                    let added = (weight * u32::from(frame_px[source + channel]) + 127) / 255;
                    let value = (u32::from(tile_pixels[target + channel]) + added).min(alpha);
                    tile_pixels[target + channel] = value as u8;
                }
            }
        }
    }

    Ok(tile_pixels)
}

/// Copies a tile's premultiplied RGBA8 buffer into the full output surface.
fn copy_tile_to_surface(
    tile_pixels: &[u8],
    surface_pixels: &mut [u8],
    surface_width: u32,
    tile_rect: DamageRect,
) {
    let row_bytes = tile_rect.width as usize * 4;
    let sw = surface_width as usize;
    let tx = tile_rect.x as usize;
    for row in 0..tile_rect.height as usize {
        let py = tile_rect.y as usize + row;
        let dst_start = (py * sw + tx) * 4;
        let src_start = row * row_bytes;
        surface_pixels[dst_start..dst_start + row_bytes]
            .copy_from_slice(&tile_pixels[src_start..src_start + row_bytes]);
    }
}

// ---------------------------------------------------------------------------
// Threaded Scroll Predictor & Frame Budget Pacer
// ---------------------------------------------------------------------------

/// Sticky positioning constraints attached to a [`ScrollLayer`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StickyConstraints {
    /// Minimum scroll offset before sticky clamping activates along X.
    pub min_offset_x: f32,
    /// Maximum scroll offset before sticky clamping releases along X.
    pub max_offset_x: f32,
    /// Minimum scroll offset before sticky clamping activates along Y.
    pub min_offset_y: f32,
    /// Maximum scroll offset before sticky clamping releases along Y.
    pub max_offset_y: f32,
}

impl StickyConstraints {
    /// Creates validated sticky constraints (`min <= max` and finite).
    pub fn new(
        min_offset_x: f32,
        max_offset_x: f32,
        min_offset_y: f32,
        max_offset_y: f32,
    ) -> Result<Self, ScrollError> {
        if !min_offset_x.is_finite()
            || !max_offset_x.is_finite()
            || !min_offset_y.is_finite()
            || !max_offset_y.is_finite()
            || min_offset_x > max_offset_x
            || min_offset_y > max_offset_y
        {
            return Err(ScrollError::InvalidBounds);
        }
        Ok(Self {
            min_offset_x,
            max_offset_x,
            min_offset_y,
            max_offset_y,
        })
    }

    /// Computes the sticky displacement for a given scroll offset.
    pub fn resolve(self, scroll_offset: (f32, f32)) -> (f32, f32) {
        let sx = (scroll_offset.0 - self.min_offset_x)
            .clamp(0.0, (self.max_offset_x - self.min_offset_x).max(0.0));
        let sy = (scroll_offset.1 - self.min_offset_y)
            .clamp(0.0, (self.max_offset_y - self.min_offset_y).max(0.0));
        (sx, sy)
    }
}

/// One scrollable layer in the [`ThreadedScroller`] tree.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollLayer {
    /// Stable layer identifier.
    pub id: u64,
    /// Total scrollable content dimensions `(width, height)` in device pixels.
    pub content_size: (f32, f32),
    /// Visible viewport dimensions `(width, height)` in device pixels.
    pub viewport_size: (f32, f32),
    /// Current scroll offset `(x, y)` clamped to `[0, max_scroll]`.
    pub offset: (f32, f32),
    /// Optional sticky positioning constraints for this layer.
    pub sticky_constraints: Option<StickyConstraints>,
}

impl ScrollLayer {
    /// Constructs a scroll layer with validated finite non-negative dimensions
    /// and an offset clamped deterministically to `[0, max_scroll]`.
    pub fn new(
        id: u64,
        content_size: (f32, f32),
        viewport_size: (f32, f32),
        offset: (f32, f32),
        sticky_constraints: Option<StickyConstraints>,
    ) -> Result<Self, ScrollError> {
        if !is_valid_size(content_size) || !is_valid_size(viewport_size) {
            return Err(ScrollError::InvalidBounds);
        }
        if !offset.0.is_finite() || !offset.1.is_finite() {
            return Err(ScrollError::NonFiniteDelta);
        }
        let mut layer = Self {
            id,
            content_size,
            viewport_size,
            offset: (0.0, 0.0),
            sticky_constraints,
        };
        let (max_x, max_y) = layer.max_scroll();
        layer.offset = (
            clamp_f64_to_f32(f64::from(offset.0), max_x),
            clamp_f64_to_f32(f64::from(offset.1), max_y),
        );
        Ok(layer)
    }

    /// Maximum valid scroll offset `(max_x, max_y)` along both axes.
    pub fn max_scroll(&self) -> (f32, f32) {
        let max_x = (f64::from(self.content_size.0) - f64::from(self.viewport_size.0)).max(0.0);
        let max_y = (f64::from(self.content_size.1) - f64::from(self.viewport_size.1)).max(0.0);
        (max_x as f32, max_y as f32)
    }
}

fn is_valid_size(size: (f32, f32)) -> bool {
    size.0.is_finite() && size.1.is_finite() && size.0 >= 0.0 && size.1 >= 0.0
}

fn clamp_f64_to_f32(value: f64, max: f32) -> f32 {
    let clamped = value.clamp(0.0, f64::from(max));
    clamped as f32
}

/// Errors produced by [`ThreadedScroller`] operations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ScrollError {
    /// Scroll layer tree reached its configured `max_layers` bound.
    LayerLimitExceeded {
        /// Maximum permitted scroll layers.
        limit: usize,
    },
    /// Scroll layer tree nesting depth exceeded `max_depth`.
    DepthLimitExceeded {
        /// Maximum permitted tree depth.
        limit: usize,
    },
    /// A layer with the same ID already exists in the tree.
    DuplicateLayer(u64),
    /// Referenced parent or target layer does not exist.
    UnknownLayer(u64),
    /// Layer dimensions, sticky bounds, or tile size were invalid.
    InvalidBounds,
    /// A scroll delta, velocity, or time step was NaN or infinite.
    NonFiniteDelta,
}

impl fmt::Display for ScrollError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LayerLimitExceeded { limit } => {
                write!(f, "scroll layer count exceeded limit {limit}")
            }
            Self::DepthLimitExceeded { limit } => {
                write!(f, "scroll tree depth exceeded limit {limit}")
            }
            Self::DuplicateLayer(id) => write!(f, "duplicate scroll layer id {id}"),
            Self::UnknownLayer(id) => write!(f, "unknown scroll layer id {id}"),
            Self::InvalidBounds => {
                f.write_str("invalid scroll dimensions, constraints, or tile size")
            }
            Self::NonFiniteDelta => f.write_str("non-finite scroll delta or velocity"),
        }
    }
}

impl std::error::Error for ScrollError {}

/// Inclusive-exclusive visible tile grid range `[col_start..col_end)` ×
/// `[row_start..row_end)` computed by [`ThreadedScroller::visible_tiles`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VisibleTileRange {
    /// First visible (or prefetched) tile column.
    pub col_start: u32,
    /// One past the last visible (or prefetched) tile column.
    pub col_end: u32,
    /// First visible (or prefetched) tile row.
    pub row_start: u32,
    /// One past the last visible (or prefetched) tile row.
    pub row_end: u32,
    /// Total tile columns across the layer's content width.
    pub total_cols: u32,
    /// Total tile rows across the layer's content height.
    pub total_rows: u32,
}

impl VisibleTileRange {
    /// Number of tiles inside the visible/prefetched range.
    pub const fn tile_count(self) -> u64 {
        (self.col_end.saturating_sub(self.col_start) as u64)
            * (self.row_end.saturating_sub(self.row_start) as u64)
    }

    /// Whether no tiles are visible.
    pub const fn is_empty(self) -> bool {
        self.col_start >= self.col_end || self.row_start >= self.row_end
    }

    /// Returns all visible tile coordinates in deterministic row-major order.
    pub fn coords(self) -> Vec<TileCoord> {
        let mut out = Vec::new();
        for row in self.row_start..self.row_end {
            for col in self.col_start..self.col_end {
                out.push(TileCoord::new(col, row));
            }
        }
        out
    }
}

/// Target display refresh rate for [`FrameBudgetPacer`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameRateTarget {
    /// 60 Hz (`16_667` microseconds per frame).
    Hz60,
    /// 120 Hz (`8_333` microseconds per frame).
    Hz120,
    /// Custom frame budget in microseconds (clamped to at least 1 us).
    Custom {
        /// Per-frame budget in microseconds.
        budget_us: u64,
    },
}

impl FrameRateTarget {
    /// Per-frame budget in microseconds.
    pub const fn budget_us(self) -> u64 {
        match self {
            Self::Hz60 => 16_667,
            Self::Hz120 => 8_333,
            Self::Custom { budget_us } => {
                if budget_us == 0 {
                    1
                } else {
                    budget_us
                }
            }
        }
    }
}

/// Outcome of recording a single frame's duration in [`FrameBudgetPacer`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FramePacingOutcome {
    /// Whether the frame finished within the configured budget.
    pub on_time: bool,
    /// Number of vsync intervals missed by this frame (`0` if on time).
    pub missed_frames: u64,
    /// Remaining slack in microseconds (`0` if over budget).
    pub slack_us: u64,
}

/// Snapshot of [`FrameBudgetPacer`] metrics.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JankMetrics {
    /// Configured frame budget in microseconds.
    pub budget_us: u64,
    /// Total frames recorded.
    pub total_frames: u64,
    /// Cumulative missed vsync intervals across all recorded frames.
    pub dropped_frames: u64,
    /// Number of frames whose duration exceeded `budget_us`.
    pub jank_frames: u64,
    /// Longest observed frame duration in microseconds.
    pub max_frame_time_us: u64,
    /// Mean duration over the bounded sliding window in microseconds.
    pub avg_frame_time_us: u64,
    /// 95th-percentile duration over the bounded sliding window in microseconds.
    pub p95_frame_time_us: u64,
    /// Fraction of frames that janked (`0.0` when no frames recorded).
    pub jank_ratio: f64,
}

/// Deterministic frame-budget pacer tracking 60 Hz / 120 Hz deadlines,
/// dropped frames, and bounded-window jank metrics.
#[derive(Clone, Debug)]
pub struct FrameBudgetPacer {
    target: FrameRateTarget,
    total_frames: u64,
    dropped_frames: u64,
    jank_frames: u64,
    max_frame_time_us: u64,
    recent_samples: [u64; PACER_WINDOW_SIZE],
    sample_count: usize,
    write_index: usize,
}

impl FrameBudgetPacer {
    /// Creates a new pacer for the specified refresh-rate target.
    pub const fn new(target: FrameRateTarget) -> Self {
        Self {
            target,
            total_frames: 0,
            dropped_frames: 0,
            jank_frames: 0,
            max_frame_time_us: 0,
            recent_samples: [0; PACER_WINDOW_SIZE],
            sample_count: 0,
            write_index: 0,
        }
    }

    /// Configured target refresh rate.
    pub const fn target(&self) -> FrameRateTarget {
        self.target
    }

    /// Per-frame budget in microseconds.
    pub const fn budget_us(&self) -> u64 {
        self.target.budget_us()
    }

    /// Total frames recorded so far.
    pub const fn total_frames(&self) -> u64 {
        self.total_frames
    }

    /// Cumulative dropped frames (missed vsync intervals).
    pub const fn dropped_frames(&self) -> u64 {
        self.dropped_frames
    }

    /// Total frames that exceeded the target budget.
    pub const fn jank_frames(&self) -> u64 {
        self.jank_frames
    }

    /// Records one completed frame duration in microseconds and returns its
    /// pacing outcome.
    pub fn record_frame(&mut self, frame_time_us: u64) -> FramePacingOutcome {
        let budget = self.budget_us();
        self.total_frames = self.total_frames.saturating_add(1);
        if frame_time_us > self.max_frame_time_us {
            self.max_frame_time_us = frame_time_us;
        }
        self.recent_samples[self.write_index] = frame_time_us;
        self.write_index = (self.write_index + 1) % PACER_WINDOW_SIZE;
        if self.sample_count < PACER_WINDOW_SIZE {
            self.sample_count += 1;
        }

        if frame_time_us <= budget {
            FramePacingOutcome {
                on_time: true,
                missed_frames: 0,
                slack_us: budget - frame_time_us,
            }
        } else {
            let missed = (frame_time_us - 1) / budget;
            self.jank_frames = self.jank_frames.saturating_add(1);
            self.dropped_frames = self.dropped_frames.saturating_add(missed);
            FramePacingOutcome {
                on_time: false,
                missed_frames: missed,
                slack_us: 0,
            }
        }
    }

    /// Computes a deterministic snapshot of jank and pacing metrics.
    pub fn metrics(&self) -> JankMetrics {
        let (avg, p95) = if self.sample_count == 0 {
            (0, 0)
        } else {
            let mut sorted = Vec::with_capacity(self.sample_count);
            let mut sum: u128 = 0;
            for i in 0..self.sample_count {
                let sample = self.recent_samples[i];
                sorted.push(sample);
                sum += u128::from(sample);
            }
            sorted.sort_unstable();
            let avg = (sum / (self.sample_count as u128)) as u64;
            let p95_idx = ((self.sample_count * 95).div_ceil(100)).saturating_sub(1);
            let p95 = sorted[p95_idx.min(self.sample_count - 1)];
            (avg, p95)
        };
        let jank_ratio = if self.total_frames == 0 {
            0.0
        } else {
            self.jank_frames as f64 / self.total_frames as f64
        };
        JankMetrics {
            budget_us: self.budget_us(),
            total_frames: self.total_frames,
            dropped_frames: self.dropped_frames,
            jank_frames: self.jank_frames,
            max_frame_time_us: self.max_frame_time_us,
            avg_frame_time_us: avg,
            p95_frame_time_us: p95,
            jank_ratio,
        }
    }

    /// Resets all accumulated pacing counters and samples.
    pub fn reset(&mut self) {
        self.total_frames = 0;
        self.dropped_frames = 0;
        self.jank_frames = 0;
        self.max_frame_time_us = 0;
        self.recent_samples = [0; PACER_WINDOW_SIZE];
        self.sample_count = 0;
        self.write_index = 0;
    }
}

/// Internal scroll-tree node wrapping a [`ScrollLayer`] with hierarchy and
/// momentum velocity state.
#[derive(Clone, Debug)]
struct ScrollTreeNode {
    layer: ScrollLayer,
    parent_id: Option<u64>,
    depth: usize,
    velocity: (f32, f32),
}

/// Bounded off-main-thread scroll-layer tree, momentum predictor, visible tile
/// culler, and [`FrameBudgetPacer`].
#[derive(Clone, Debug)]
pub struct ThreadedScroller {
    max_layers: usize,
    max_depth: usize,
    nodes: HashMap<u64, ScrollTreeNode>,
    pacer: FrameBudgetPacer,
}

impl ThreadedScroller {
    /// Creates a new bounded scroller with the given refresh-rate target and
    /// default tree bounds.
    pub fn new(target: FrameRateTarget) -> Self {
        Self {
            max_layers: DEFAULT_MAX_SCROLL_LAYERS,
            max_depth: DEFAULT_MAX_SCROLL_DEPTH,
            nodes: HashMap::new(),
            pacer: FrameBudgetPacer::new(target),
        }
    }

    /// Creates a scroller with explicit layer count and nesting depth bounds.
    pub fn with_limits(
        target: FrameRateTarget,
        max_layers: usize,
        max_depth: usize,
    ) -> Result<Self, ScrollError> {
        if max_layers == 0 || max_depth == 0 {
            return Err(ScrollError::InvalidBounds);
        }
        Ok(Self {
            max_layers,
            max_depth,
            nodes: HashMap::new(),
            pacer: FrameBudgetPacer::new(target),
        })
    }

    /// Number of scroll layers registered in the tree.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether the scroll tree has no layers.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Read-only access to the [`FrameBudgetPacer`].
    pub const fn pacer(&self) -> &FrameBudgetPacer {
        &self.pacer
    }

    /// Mutable access to the [`FrameBudgetPacer`].
    pub fn pacer_mut(&mut self) -> &mut FrameBudgetPacer {
        &mut self.pacer
    }

    /// Inserts a scroll layer into the bounded scroll-node tree with an
    /// optional parent layer ID.
    pub fn add_layer(
        &mut self,
        layer: ScrollLayer,
        parent_id: Option<u64>,
    ) -> Result<(), ScrollError> {
        if self.nodes.len() >= self.max_layers {
            return Err(ScrollError::LayerLimitExceeded {
                limit: self.max_layers,
            });
        }
        if self.nodes.contains_key(&layer.id) {
            return Err(ScrollError::DuplicateLayer(layer.id));
        }
        let validated = ScrollLayer::new(
            layer.id,
            layer.content_size,
            layer.viewport_size,
            layer.offset,
            layer.sticky_constraints,
        )?;
        let depth = match parent_id {
            None => 1,
            Some(pid) => {
                let parent = self.nodes.get(&pid).ok_or(ScrollError::UnknownLayer(pid))?;
                let next_depth =
                    parent
                        .depth
                        .checked_add(1)
                        .ok_or(ScrollError::DepthLimitExceeded {
                            limit: self.max_depth,
                        })?;
                if next_depth > self.max_depth {
                    return Err(ScrollError::DepthLimitExceeded {
                        limit: self.max_depth,
                    });
                }
                next_depth
            }
        };
        self.nodes.insert(
            validated.id,
            ScrollTreeNode {
                layer: validated,
                parent_id,
                depth,
                velocity: (0.0, 0.0),
            },
        );
        Ok(())
    }

    /// Returns a copy of the registered [`ScrollLayer`] if present.
    pub fn layer(&self, layer_id: u64) -> Option<ScrollLayer> {
        self.nodes.get(&layer_id).map(|n| n.layer)
    }

    /// Returns the parent ID of `layer_id` if registered.
    pub fn parent_of(&self, layer_id: u64) -> Option<u64> {
        self.nodes.get(&layer_id).and_then(|n| n.parent_id)
    }

    /// Applies a scroll delta `(delta_x, delta_y)` to `layer_id`, clamping
    /// deterministically to `[0, max_scroll]` using `f64` intermediates so
    /// large finite deltas never overflow. Non-finite deltas fail atomically
    /// without mutating state.
    pub fn scroll_by(
        &mut self,
        layer_id: u64,
        delta_x: f32,
        delta_y: f32,
    ) -> Result<(f32, f32), ScrollError> {
        if !delta_x.is_finite() || !delta_y.is_finite() {
            return Err(ScrollError::NonFiniteDelta);
        }
        let node = self
            .nodes
            .get_mut(&layer_id)
            .ok_or(ScrollError::UnknownLayer(layer_id))?;
        let (max_x, max_y) = node.layer.max_scroll();
        let next_x = clamp_f64_to_f32(f64::from(node.layer.offset.0) + f64::from(delta_x), max_x);
        let next_y = clamp_f64_to_f32(f64::from(node.layer.offset.1) + f64::from(delta_y), max_y);
        node.layer.offset = (next_x, next_y);
        Ok(node.layer.offset)
    }

    /// Applies a wheel delta and updates the layer's instantaneous scroll
    /// velocity (pixels per second) for prediction.
    pub fn apply_wheel_delta(
        &mut self,
        layer_id: u64,
        delta_x: f32,
        delta_y: f32,
        dt_secs: f32,
    ) -> Result<(f32, f32), ScrollError> {
        if !delta_x.is_finite() || !delta_y.is_finite() || !dt_secs.is_finite() || dt_secs <= 0.0 {
            return Err(ScrollError::NonFiniteDelta);
        }
        let before = self
            .nodes
            .get(&layer_id)
            .ok_or(ScrollError::UnknownLayer(layer_id))?
            .layer
            .offset;
        let after = self.scroll_by(layer_id, delta_x, delta_y)?;
        if let Some(node) = self.nodes.get_mut(&layer_id) {
            let vx = (f64::from(after.0) - f64::from(before.0)) / f64::from(dt_secs);
            let vy = (f64::from(after.1) - f64::from(before.1)) / f64::from(dt_secs);
            node.velocity = (
                vx.clamp(f64::from(-f32::MAX), f64::from(f32::MAX)) as f32,
                vy.clamp(f64::from(-f32::MAX), f64::from(f32::MAX)) as f32,
            );
        }
        Ok(after)
    }

    /// Sets the layer's momentum velocity (pixels per second) explicitly.
    pub fn set_velocity(&mut self, layer_id: u64, vx: f32, vy: f32) -> Result<(), ScrollError> {
        if !vx.is_finite() || !vy.is_finite() {
            return Err(ScrollError::NonFiniteDelta);
        }
        let node = self
            .nodes
            .get_mut(&layer_id)
            .ok_or(ScrollError::UnknownLayer(layer_id))?;
        node.velocity = (vx, vy);
        Ok(())
    }

    /// Advances momentum scrolling by `dt_secs` with deterministic linear
    /// damping `decay = (1.0 - friction * dt_secs).clamp(0.0, 1.0)`.
    pub fn step_momentum(
        &mut self,
        layer_id: u64,
        dt_secs: f32,
        friction: f32,
    ) -> Result<(f32, f32), ScrollError> {
        if !dt_secs.is_finite() || !friction.is_finite() || dt_secs < 0.0 || friction < 0.0 {
            return Err(ScrollError::NonFiniteDelta);
        }
        let (vx, vy) = self
            .nodes
            .get(&layer_id)
            .ok_or(ScrollError::UnknownLayer(layer_id))?
            .velocity;
        let dx = (f64::from(vx) * f64::from(dt_secs))
            .clamp(f64::from(-f32::MAX), f64::from(f32::MAX)) as f32;
        let dy = (f64::from(vy) * f64::from(dt_secs))
            .clamp(f64::from(-f32::MAX), f64::from(f32::MAX)) as f32;
        let offset = self.scroll_by(layer_id, dx, dy)?;
        let decay = (1.0_f64 - f64::from(friction) * f64::from(dt_secs)).clamp(0.0, 1.0);
        if let Some(node) = self.nodes.get_mut(&layer_id) {
            node.velocity = (
                (f64::from(vx) * decay) as f32,
                (f64::from(vy) * decay) as f32,
            );
        }
        Ok(offset)
    }

    /// Predicts the layer's scroll offset `lookahead_ms` milliseconds ahead
    /// based on current velocity, clamped deterministically to `[0, max_scroll]`.
    pub fn predict_offset(
        &self,
        layer_id: u64,
        lookahead_ms: f32,
    ) -> Result<(f32, f32), ScrollError> {
        if !lookahead_ms.is_finite() || lookahead_ms < 0.0 {
            return Err(ScrollError::NonFiniteDelta);
        }
        let node = self
            .nodes
            .get(&layer_id)
            .ok_or(ScrollError::UnknownLayer(layer_id))?;
        let dt_secs = f64::from(lookahead_ms) / 1_000.0;
        let (max_x, max_y) = node.layer.max_scroll();
        let px = clamp_f64_to_f32(
            f64::from(node.layer.offset.0) + f64::from(node.velocity.0) * dt_secs,
            max_x,
        );
        let py = clamp_f64_to_f32(
            f64::from(node.layer.offset.1) + f64::from(node.velocity.1) * dt_secs,
            max_y,
        );
        Ok((px, py))
    }

    /// Resolves sticky positioning displacement for `layer_id`, returning
    /// `(0.0, 0.0)` when the layer has no sticky constraints.
    pub fn sticky_offset(&self, layer_id: u64) -> Result<(f32, f32), ScrollError> {
        let node = self
            .nodes
            .get(&layer_id)
            .ok_or(ScrollError::UnknownLayer(layer_id))?;
        Ok(match node.layer.sticky_constraints {
            Some(c) => c.resolve(node.layer.offset),
            None => (0.0, 0.0),
        })
    }

    /// Computes the visible tile range for `layer_id` expanded by
    /// `prefetch_tiles` on every edge, clamped strictly to the layer's tile
    /// grid using checked arithmetic.
    pub fn visible_tiles(
        &self,
        layer_id: u64,
        tile_size: u32,
        prefetch_tiles: u32,
    ) -> Result<VisibleTileRange, ScrollError> {
        if tile_size == 0 {
            return Err(ScrollError::InvalidBounds);
        }
        let node = self
            .nodes
            .get(&layer_id)
            .ok_or(ScrollError::UnknownLayer(layer_id))?;
        let cw = node.layer.content_size.0.ceil() as u32;
        let ch = node.layer.content_size.1.ceil() as u32;
        let total_cols = cw.div_ceil(tile_size);
        let total_rows = ch.div_ceil(tile_size);
        if total_cols == 0
            || total_rows == 0
            || node.layer.viewport_size.0 <= 0.0
            || node.layer.viewport_size.1 <= 0.0
        {
            return Ok(VisibleTileRange {
                col_start: 0,
                col_end: 0,
                row_start: 0,
                row_end: 0,
                total_cols,
                total_rows,
            });
        }
        let ts = f64::from(tile_size);
        let x0 = f64::from(node.layer.offset.0).max(0.0);
        let y0 = f64::from(node.layer.offset.1).max(0.0);
        let x1 = (x0 + f64::from(node.layer.viewport_size.0)).min(f64::from(cw));
        let y1 = (y0 + f64::from(node.layer.viewport_size.1)).min(f64::from(ch));

        let raw_col_start = (x0 / ts).floor().max(0.0) as u32;
        let raw_row_start = (y0 / ts).floor().max(0.0) as u32;
        let raw_col_end = ((x1 / ts).ceil().max(0.0) as u32).min(total_cols);
        let raw_row_end = ((y1 / ts).ceil().max(0.0) as u32).min(total_rows);

        let col_start = raw_col_start.saturating_sub(prefetch_tiles);
        let row_start = raw_row_start.saturating_sub(prefetch_tiles);
        let col_end = raw_col_end.saturating_add(prefetch_tiles).min(total_cols);
        let row_end = raw_row_end.saturating_add(prefetch_tiles).min(total_rows);

        Ok(VisibleTileRange {
            col_start,
            col_end,
            row_start,
            row_end,
            total_cols,
            total_rows,
        })
    }
}

// ---------------------------------------------------------------------------
// Off-Main-Thread Compositor
// ---------------------------------------------------------------------------

/// Owned layer payload sent across the main-thread / compositor-thread boundary.
#[derive(Clone, Debug)]
pub struct OwnedLayer {
    /// Optional layer identifier for scroll and transform targeting.
    pub layer_id: u64,
    /// Premultiplied RGBA8 frame pixels.
    pub frame: Surface,
    /// Destination rectangle `(x, y, width, height)` in page pixels.
    pub rect: (u32, u32, u32, u32),
    /// Per-pixel coverage weights (`width * height` bytes).
    pub coverage: Vec<u8>,
}

/// Compositor-driven 2D transform applied independently of the main thread.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayerTransform {
    /// Horizontal translation in device pixels.
    pub translate_x: f32,
    /// Vertical translation in device pixels.
    pub translate_y: f32,
    /// Horizontal scale factor.
    pub scale_x: f32,
    /// Vertical scale factor.
    pub scale_y: f32,
    /// Layer opacity in `[0.0, 1.0]`.
    pub opacity: f32,
}

impl Default for LayerTransform {
    fn default() -> Self {
        Self::identity()
    }
}

impl LayerTransform {
    /// Identity transform (`translate = (0, 0)`, `scale = (1, 1)`, `opacity = 1`).
    pub const fn identity() -> Self {
        Self {
            translate_x: 0.0,
            translate_y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            opacity: 1.0,
        }
    }

    /// Pure translation transform.
    pub const fn translate(translate_x: f32, translate_y: f32) -> Self {
        Self {
            translate_x,
            translate_y,
            scale_x: 1.0,
            scale_y: 1.0,
            opacity: 1.0,
        }
    }

    /// Whether all fields are finite.
    pub fn is_finite(self) -> bool {
        self.translate_x.is_finite()
            && self.translate_y.is_finite()
            && self.scale_x.is_finite()
            && self.scale_y.is_finite()
            && self.opacity.is_finite()
    }
}

/// Typed commands accepted by [`OffMainThreadCompositor`].
#[derive(Clone, Debug)]
pub enum CompositorCommand {
    /// Commits a new frame (base page + owned layers + optional damage rects).
    CommitFrame {
        /// Monotonic frame identifier.
        frame_id: u64,
        /// Base page surface.
        page: Surface,
        /// Layers to composite in order.
        layers: Vec<OwnedLayer>,
        /// Optional explicit damage rectangles; `None` relies on tile content hashes.
        damage: Option<Vec<DamageRect>>,
    },
    /// Applies an off-main-thread scroll delta to `layer_id` and recomposites
    /// using cached tiles when a committed frame exists.
    ScrollBy {
        /// Target scroll layer ID.
        layer_id: u64,
        /// Horizontal scroll delta in device pixels.
        delta_x: f32,
        /// Vertical scroll delta in device pixels.
        delta_y: f32,
    },
    /// Updates a compositor-driven transform on `layer_id` and recomposites
    /// independently of the main thread.
    SetTransform {
        /// Target layer ID.
        layer_id: u64,
        /// New transform state.
        transform: LayerTransform,
    },
    /// Cancels pending or future commits up to and including `frame_id`.
    Cancel {
        /// Highest frame ID to cancel.
        frame_id: u64,
    },
    /// Requests clean termination of the compositor worker thread.
    Shutdown,
}

/// Frame output produced by the dedicated compositor worker thread.
#[derive(Clone, Debug)]
pub struct CompositorFrameResult {
    /// Identifier of the composited frame.
    pub frame_id: u64,
    /// Cumulative dropped frames tracked by the compositor thread.
    pub dropped_frames: u64,
    /// Wall-clock compositing duration on the worker thread in microseconds.
    pub composite_time_us: u64,
    /// Number of tiles reused from [`TileCache`] during this frame.
    pub reused_tiles: usize,
    /// Number of tiles rasterized during this frame.
    pub rasterized_tiles: usize,
    /// Final composited premultiplied RGBA8 surface.
    pub surface: Surface,
}

/// Configuration for [`OffMainThreadCompositor`].
#[derive(Clone, Debug)]
pub struct CompositorThreadConfig {
    /// Tile rasterizer and cache budgets.
    pub tile_config: TileConfig,
    /// Refresh-rate target for the worker's [`FrameBudgetPacer`].
    pub frame_rate: FrameRateTarget,
    /// Bounded capacity of the inbound command channel.
    pub command_queue_capacity: usize,
    /// Bounded capacity of the outbound result channel.
    pub result_queue_capacity: usize,
    /// Maximum number of scroll layers managed by the compositor thread.
    pub max_scroll_layers: usize,
    /// Maximum number of tracked layer transforms.
    pub max_transforms: usize,
    /// Initial scroll layers registered on the compositor thread.
    pub initial_scroll_layers: Vec<ScrollLayer>,
}

impl Default for CompositorThreadConfig {
    fn default() -> Self {
        Self {
            tile_config: TileConfig::default(),
            frame_rate: FrameRateTarget::Hz60,
            command_queue_capacity: DEFAULT_COMMAND_QUEUE_CAPACITY,
            result_queue_capacity: DEFAULT_RESULT_QUEUE_CAPACITY,
            max_scroll_layers: DEFAULT_MAX_SCROLL_LAYERS,
            max_transforms: DEFAULT_MAX_TRANSFORMS,
            initial_scroll_layers: Vec::new(),
        }
    }
}

/// Errors returned when constructing or communicating with
/// [`OffMainThreadCompositor`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CompositorThreadError {
    /// Invalid tile configuration.
    Tile(TileError),
    /// Invalid scroll configuration.
    Scroll(ScrollError),
    /// Channel capacity or transform limit was zero.
    InvalidCapacity(&'static str),
    /// Failed to spawn the compositor worker thread.
    SpawnFailed(String),
    /// Bounded command queue is currently full (backpressure).
    QueueFull,
    /// The compositor worker thread has already shut down.
    Disconnected,
}

impl fmt::Display for CompositorThreadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tile(err) => write!(f, "tile config error: {err}"),
            Self::Scroll(err) => write!(f, "scroll config error: {err}"),
            Self::InvalidCapacity(msg) => write!(f, "invalid compositor queue capacity: {msg}"),
            Self::SpawnFailed(msg) => write!(f, "failed to spawn compositor thread: {msg}"),
            Self::QueueFull => f.write_str("compositor command queue is full"),
            Self::Disconnected => f.write_str("compositor worker thread disconnected"),
        }
    }
}

impl std::error::Error for CompositorThreadError {}

/// Lock-light observable telemetry snapshot updated by the compositor thread.
#[derive(Clone, Debug)]
struct SharedTelemetry {
    worker_thread_id: Option<ThreadId>,
    scroll_offsets: HashMap<u64, (f32, f32)>,
    transforms: HashMap<u64, LayerTransform>,
    processed_commands: u64,
    dropped_frames: u64,
    jank_metrics: JankMetrics,
}

impl SharedTelemetry {
    fn new(frame_rate: FrameRateTarget) -> Self {
        Self {
            worker_thread_id: None,
            scroll_offsets: HashMap::new(),
            transforms: HashMap::new(),
            processed_commands: 0,
            dropped_frames: 0,
            jank_metrics: FrameBudgetPacer::new(frame_rate).metrics(),
        }
    }
}

/// Dedicated off-main-thread compositor owning a bounded worker thread,
/// [`GpuTileRasterizer`], [`ThreadedScroller`], and typed command/result
/// channels.
pub struct OffMainThreadCompositor {
    sender: Option<SyncSender<CompositorCommand>>,
    receiver: mpsc::Receiver<CompositorFrameResult>,
    handle: Option<JoinHandle<()>>,
    telemetry: Arc<Mutex<SharedTelemetry>>,
}

impl fmt::Debug for OffMainThreadCompositor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OffMainThreadCompositor")
            .field("running", &self.handle.is_some())
            .finish_non_exhaustive()
    }
}

impl OffMainThreadCompositor {
    /// Spawns a new bounded off-main-thread compositor worker.
    pub fn spawn(config: CompositorThreadConfig) -> Result<Self, CompositorThreadError> {
        config
            .tile_config
            .validate()
            .map_err(CompositorThreadError::Tile)?;
        if config.command_queue_capacity == 0 {
            return Err(CompositorThreadError::InvalidCapacity(
                "command_queue_capacity must be non-zero",
            ));
        }
        if config.result_queue_capacity == 0 {
            return Err(CompositorThreadError::InvalidCapacity(
                "result_queue_capacity must be non-zero",
            ));
        }
        if config.max_transforms == 0 {
            return Err(CompositorThreadError::InvalidCapacity(
                "max_transforms must be non-zero",
            ));
        }

        let rasterizer =
            GpuTileRasterizer::new(config.tile_config).map_err(CompositorThreadError::Tile)?;
        let mut scroller = ThreadedScroller::with_limits(
            config.frame_rate,
            config.max_scroll_layers,
            DEFAULT_MAX_SCROLL_DEPTH,
        )
        .map_err(CompositorThreadError::Scroll)?;
        for layer in &config.initial_scroll_layers {
            scroller
                .add_layer(*layer, None)
                .map_err(CompositorThreadError::Scroll)?;
        }

        let (cmd_tx, cmd_rx) =
            mpsc::sync_channel::<CompositorCommand>(config.command_queue_capacity);
        let (res_tx, res_rx) =
            mpsc::sync_channel::<CompositorFrameResult>(config.result_queue_capacity);

        let telemetry = Arc::new(Mutex::new(SharedTelemetry::new(config.frame_rate)));
        if let Ok(mut guard) = telemetry.lock() {
            for layer in &config.initial_scroll_layers {
                if let Some(actual) = scroller.layer(layer.id) {
                    guard.scroll_offsets.insert(actual.id, actual.offset);
                }
            }
        }
        let worker_telemetry = Arc::clone(&telemetry);
        let max_transforms = config.max_transforms;

        let handle = thread::Builder::new()
            .name("rustic-compositor".to_owned())
            .spawn(move || {
                compositor_worker_loop(
                    rasterizer,
                    scroller,
                    max_transforms,
                    cmd_rx,
                    res_tx,
                    worker_telemetry,
                );
            })
            .map_err(|err| CompositorThreadError::SpawnFailed(err.to_string()))?;

        Ok(Self {
            sender: Some(cmd_tx),
            receiver: res_rx,
            handle: Some(handle),
            telemetry,
        })
    }

    /// Submits a command without blocking the caller; returns
    /// [`CompositorThreadError::QueueFull`] if the bounded queue is full.
    pub fn try_send(&self, command: CompositorCommand) -> Result<(), CompositorThreadError> {
        let sender = self
            .sender
            .as_ref()
            .ok_or(CompositorThreadError::Disconnected)?;
        match sender.try_send(command) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(CompositorThreadError::QueueFull),
            Err(TrySendError::Disconnected(_)) => Err(CompositorThreadError::Disconnected),
        }
    }

    /// Submits a command, waiting only if the bounded command queue is full.
    pub fn send(&self, command: CompositorCommand) -> Result<(), CompositorThreadError> {
        let sender = self
            .sender
            .as_ref()
            .ok_or(CompositorThreadError::Disconnected)?;
        sender
            .send(command)
            .map_err(|_| CompositorThreadError::Disconnected)
    }

    /// Attempts to receive the next completed frame without blocking.
    pub fn try_recv(&self) -> Result<Option<CompositorFrameResult>, CompositorThreadError> {
        match self.receiver.try_recv() {
            Ok(result) => Ok(Some(result)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(CompositorThreadError::Disconnected),
        }
    }

    /// Waits up to `timeout` for the next completed frame from the worker thread.
    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> Result<Option<CompositorFrameResult>, CompositorThreadError> {
        match self.receiver.recv_timeout(timeout) {
            Ok(result) => Ok(Some(result)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(CompositorThreadError::Disconnected),
        }
    }

    /// Returns the OS [`ThreadId`] of the dedicated compositor worker once
    /// started.
    pub fn worker_thread_id(&self) -> Option<ThreadId> {
        self.telemetry
            .lock()
            .ok()
            .and_then(|guard| guard.worker_thread_id)
    }

    /// Returns the latest scroll offset recorded by the compositor thread for
    /// `layer_id`.
    pub fn scroll_offset(&self, layer_id: u64) -> Option<(f32, f32)> {
        self.telemetry
            .lock()
            .ok()
            .and_then(|guard| guard.scroll_offsets.get(&layer_id).copied())
    }

    /// Returns the latest compositor-driven transform for `layer_id`.
    pub fn transform(&self, layer_id: u64) -> Option<LayerTransform> {
        self.telemetry
            .lock()
            .ok()
            .and_then(|guard| guard.transforms.get(&layer_id).copied())
    }

    /// Total commands processed by the compositor worker so far.
    pub fn processed_commands(&self) -> u64 {
        self.telemetry
            .lock()
            .map(|guard| guard.processed_commands)
            .unwrap_or(0)
    }

    /// Latest [`JankMetrics`] snapshot from the compositor worker's pacer.
    pub fn jank_metrics(&self) -> Option<JankMetrics> {
        self.telemetry.lock().ok().map(|guard| guard.jank_metrics)
    }

    /// Requests graceful shutdown and joins the compositor worker thread.
    pub fn shutdown(mut self) -> Result<(), CompositorThreadError> {
        self.stop_worker();
        Ok(())
    }

    fn stop_worker(&mut self) {
        if let Some(sender) = self.sender.take() {
            let _ = sender.try_send(CompositorCommand::Shutdown);
            drop(sender);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for OffMainThreadCompositor {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

struct CommittedScene {
    page: Surface,
    layers: Vec<OwnedLayer>,
}

fn compositor_worker_loop(
    mut rasterizer: GpuTileRasterizer,
    mut scroller: ThreadedScroller,
    max_transforms: usize,
    cmd_rx: mpsc::Receiver<CompositorCommand>,
    res_tx: SyncSender<CompositorFrameResult>,
    telemetry: Arc<Mutex<SharedTelemetry>>,
) {
    let tid = thread::current().id();
    if let Ok(mut guard) = telemetry.lock() {
        guard.worker_thread_id = Some(tid);
    }

    let mut scene: Option<CommittedScene> = None;
    let mut transforms: HashMap<u64, LayerTransform> = HashMap::new();
    let mut next_frame_id: u64 = 0;
    let mut cancelled_up_to: u64 = 0;
    let mut dropped_frames: u64 = 0;
    let mut processed_commands: u64 = 0;

    while let Ok(command) = cmd_rx.recv() {
        processed_commands = processed_commands.saturating_add(1);
        match command {
            CompositorCommand::Shutdown => {
                sync_telemetry(
                    &telemetry,
                    &scroller,
                    &transforms,
                    processed_commands,
                    dropped_frames,
                );
                break;
            }
            CompositorCommand::Cancel { frame_id } => {
                if frame_id > cancelled_up_to {
                    cancelled_up_to = frame_id;
                }
            }
            CompositorCommand::CommitFrame {
                frame_id,
                page,
                layers,
                damage,
            } => {
                if frame_id <= cancelled_up_to {
                    dropped_frames = dropped_frames.saturating_add(1);
                    sync_telemetry(
                        &telemetry,
                        &scroller,
                        &transforms,
                        processed_commands,
                        dropped_frames,
                    );
                    continue;
                }
                next_frame_id = next_frame_id.max(frame_id);
                let start = Instant::now();
                let borrowed: Vec<Layer<'_>> = layers
                    .iter()
                    .map(|l| Layer {
                        frame: &l.frame,
                        rect: l.rect,
                        coverage: &l.coverage,
                    })
                    .collect();
                let raster = rasterizer.rasterize_frame(&page, &borrowed, damage.as_deref());
                let elapsed_us = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
                let pacing = scroller.pacer_mut().record_frame(elapsed_us);
                dropped_frames = dropped_frames.saturating_add(pacing.missed_frames);

                match raster {
                    Ok(out) => {
                        scene = Some(CommittedScene { page, layers });
                        let frame_result = CompositorFrameResult {
                            frame_id,
                            dropped_frames,
                            composite_time_us: elapsed_us,
                            reused_tiles: out.reused_tiles,
                            rasterized_tiles: out.rasterized_tiles,
                            surface: out.surface,
                        };
                        sync_telemetry(
                            &telemetry,
                            &scroller,
                            &transforms,
                            processed_commands,
                            dropped_frames,
                        );
                        if let Err(TrySendError::Full(_)) = res_tx.try_send(frame_result) {
                            dropped_frames = dropped_frames.saturating_add(1);
                        }
                    }
                    Err(_) => {
                        dropped_frames = dropped_frames.saturating_add(1);
                    }
                }
            }
            CompositorCommand::ScrollBy {
                layer_id,
                delta_x,
                delta_y,
            } => {
                if scroller.scroll_by(layer_id, delta_x, delta_y).is_err() {
                    // Auto-register a default bounded scroll layer when a scene
                    // is active and capacity remains; ignore invalid deltas.
                    if delta_x.is_finite() && delta_y.is_finite() {
                        if let Some(ref current) = scene {
                            let size = (current.page.width() as f32, current.page.height() as f32);
                            if let Ok(default_layer) = ScrollLayer::new(
                                layer_id,
                                (size.0 * 2.0, size.1 * 2.0),
                                size,
                                (0.0, 0.0),
                                None,
                            ) {
                                if scroller.add_layer(default_layer, None).is_ok() {
                                    let _ = scroller.scroll_by(layer_id, delta_x, delta_y);
                                }
                            }
                        }
                    }
                }

                if let Some(ref current) = scene {
                    next_frame_id = next_frame_id.saturating_add(1);
                    let frame_id = next_frame_id;
                    let start = Instant::now();
                    let adjusted = apply_compositor_state(current, &scroller, &transforms);
                    let borrowed: Vec<Layer<'_>> = adjusted
                        .iter()
                        .map(|l| Layer {
                            frame: &l.frame,
                            rect: l.rect,
                            coverage: &l.coverage,
                        })
                        .collect();
                    let raster = rasterizer.rasterize_frame(&current.page, &borrowed, None);
                    let elapsed_us = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
                    let pacing = scroller.pacer_mut().record_frame(elapsed_us);
                    dropped_frames = dropped_frames.saturating_add(pacing.missed_frames);

                    match raster {
                        Ok(out) => {
                            let frame_result = CompositorFrameResult {
                                frame_id,
                                dropped_frames,
                                composite_time_us: elapsed_us,
                                reused_tiles: out.reused_tiles,
                                rasterized_tiles: out.rasterized_tiles,
                                surface: out.surface,
                            };
                            sync_telemetry(
                                &telemetry,
                                &scroller,
                                &transforms,
                                processed_commands,
                                dropped_frames,
                            );
                            if let Err(TrySendError::Full(_)) = res_tx.try_send(frame_result) {
                                dropped_frames = dropped_frames.saturating_add(1);
                            }
                        }
                        Err(_) => {
                            dropped_frames = dropped_frames.saturating_add(1);
                        }
                    }
                }
            }
            CompositorCommand::SetTransform {
                layer_id,
                transform,
            } => {
                if transform.is_finite()
                    && (transforms.contains_key(&layer_id) || transforms.len() < max_transforms)
                {
                    transforms.insert(layer_id, transform);
                }

                if let Some(ref current) = scene {
                    next_frame_id = next_frame_id.saturating_add(1);
                    let frame_id = next_frame_id;
                    let start = Instant::now();
                    let adjusted = apply_compositor_state(current, &scroller, &transforms);
                    let borrowed: Vec<Layer<'_>> = adjusted
                        .iter()
                        .map(|l| Layer {
                            frame: &l.frame,
                            rect: l.rect,
                            coverage: &l.coverage,
                        })
                        .collect();
                    let raster = rasterizer.rasterize_frame(&current.page, &borrowed, None);
                    let elapsed_us = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
                    let pacing = scroller.pacer_mut().record_frame(elapsed_us);
                    dropped_frames = dropped_frames.saturating_add(pacing.missed_frames);

                    match raster {
                        Ok(out) => {
                            let frame_result = CompositorFrameResult {
                                frame_id,
                                dropped_frames,
                                composite_time_us: elapsed_us,
                                reused_tiles: out.reused_tiles,
                                rasterized_tiles: out.rasterized_tiles,
                                surface: out.surface,
                            };
                            sync_telemetry(
                                &telemetry,
                                &scroller,
                                &transforms,
                                processed_commands,
                                dropped_frames,
                            );
                            if let Err(TrySendError::Full(_)) = res_tx.try_send(frame_result) {
                                dropped_frames = dropped_frames.saturating_add(1);
                            }
                        }
                        Err(_) => {
                            dropped_frames = dropped_frames.saturating_add(1);
                        }
                    }
                }
            }
        }

        sync_telemetry(
            &telemetry,
            &scroller,
            &transforms,
            processed_commands,
            dropped_frames,
        );
    }
}

fn sync_telemetry(
    telemetry: &Arc<Mutex<SharedTelemetry>>,
    scroller: &ThreadedScroller,
    transforms: &HashMap<u64, LayerTransform>,
    processed_commands: u64,
    dropped_frames: u64,
) {
    if let Ok(mut guard) = telemetry.lock() {
        guard.scroll_offsets.clear();
        for (&id, node) in &scroller.nodes {
            guard.scroll_offsets.insert(id, node.layer.offset);
        }
        guard.transforms = transforms.clone();
        guard.processed_commands = processed_commands;
        guard.dropped_frames = dropped_frames;
        guard.jank_metrics = scroller.pacer().metrics();
    }
}

/// Applies compositor-thread scroll offsets and layer transforms to committed
/// layers, clipping destination rects safely to the page surface.
fn apply_compositor_state(
    scene: &CommittedScene,
    scroller: &ThreadedScroller,
    transforms: &HashMap<u64, LayerTransform>,
) -> Vec<OwnedLayer> {
    let page_w = i64::from(scene.page.width());
    let page_h = i64::from(scene.page.height());
    let mut out = Vec::with_capacity(scene.layers.len());

    for layer in &scene.layers {
        let (scroll_x, scroll_y) = scroller
            .layer(layer.layer_id)
            .map(|l| (f64::from(l.offset.0), f64::from(l.offset.1)))
            .unwrap_or((0.0, 0.0));
        let transform = transforms
            .get(&layer.layer_id)
            .copied()
            .unwrap_or_else(LayerTransform::identity);

        let shift_x = (f64::from(transform.translate_x) - scroll_x).round() as i64;
        let shift_y = (f64::from(transform.translate_y) - scroll_y).round() as i64;
        let opacity = transform.opacity.clamp(0.0, 1.0);

        let (lx, ly, lw, lh) = layer.rect;
        let dst_x0 = i64::from(lx).saturating_add(shift_x);
        let dst_y0 = i64::from(ly).saturating_add(shift_y);
        let dst_x1 = dst_x0.saturating_add(i64::from(lw));
        let dst_y1 = dst_y0.saturating_add(i64::from(lh));

        let clip_x0 = dst_x0.max(0).min(page_w);
        let clip_y0 = dst_y0.max(0).min(page_h);
        let clip_x1 = dst_x1.max(0).min(page_w);
        let clip_y1 = dst_y1.max(0).min(page_h);

        if clip_x0 >= clip_x1 || clip_y0 >= clip_y1 {
            continue;
        }

        let new_w = (clip_x1 - clip_x0) as u32;
        let new_h = (clip_y1 - clip_y0) as u32;
        let src_off_x = (clip_x0 - dst_x0) as u32;
        let src_off_y = (clip_y0 - dst_y0) as u32;

        let mut new_coverage = Vec::with_capacity((new_w as usize) * (new_h as usize));
        for row in 0..new_h {
            let src_row = (src_off_y + row) as usize;
            let base = src_row * (lw as usize) + (src_off_x as usize);
            for col in 0..new_w as usize {
                let raw = layer.coverage[base + col];
                let scaled = if (opacity - 1.0).abs() < f32::EPSILON {
                    raw
                } else {
                    (f32::from(raw) * opacity).round().clamp(0.0, 255.0) as u8
                };
                new_coverage.push(scaled);
            }
        }

        // Crop frame if the left/top edge was clipped so edge semantics remain exact.
        let adjusted_frame = if src_off_x == 0 && src_off_y == 0 {
            layer.frame.clone()
        } else {
            crop_or_clamp_frame(&layer.frame, src_off_x, src_off_y, new_w, new_h)
        };

        out.push(OwnedLayer {
            layer_id: layer.layer_id,
            frame: adjusted_frame,
            rect: (clip_x0 as u32, clip_y0 as u32, new_w, new_h),
            coverage: new_coverage,
        });
    }

    out
}

/// Extracts the visible slice of a shifted layer frame, preserving edge-pixel
/// clamping semantics when `src_off_x`/`src_off_y` extend past the frame size.
fn crop_or_clamp_frame(
    frame: &Surface,
    src_off_x: u32,
    src_off_y: u32,
    width: u32,
    height: u32,
) -> Surface {
    let fw = frame.width();
    let fh = frame.height();
    let src_px = frame.premultiplied();
    let mut pixels = vec![0u8; (width as usize) * (height as usize) * 4];
    for row in 0..height {
        let sy = (src_off_y + row).min(fh - 1) as usize;
        for col in 0..width {
            let sx = (src_off_x + col).min(fw - 1) as usize;
            let s = (sy * fw as usize + sx) * 4;
            let d = (row as usize * width as usize + col as usize) * 4;
            pixels[d..d + 4].copy_from_slice(&src_px[s..s + 4]);
        }
    }
    Surface::from_premultiplied(width, height, pixels, RasterLimits::default())
        .unwrap_or_else(|| frame.clone())
}
