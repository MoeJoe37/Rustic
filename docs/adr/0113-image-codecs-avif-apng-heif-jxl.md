# ADR 0113 — Image codecs: APNG, AVIF, and reviewed HEIF/JPEG XL decisions

Date: 2026-12-02
Status: Accepted for M11

## Context

By M9, `rustic-codecs` decoded PNG, JPEG, GIF, and WebP (VP8/VP8L) in safe,
bounded Rust (`ADR 0009`). M11 (`graphics.images`) adds Animated PNG (APNG) and
AVIF support and requires reviewed, documented decisions for HEIF/HEIC and
JPEG XL ([ROADMAP.md](../ROADMAP.md#14-m11--web-platform-parity)).

## Decision

1. **APNG supported in-tree (`rustic-codecs::apng`):**
   - Full PNG/APNG chunk parsing (`IHDR`, `acTL`, `fcTL`, `IDAT`, `fdAT`,
     `IEND`), CRC32 validation, monotonic sequence-number enforcement across
     `fcTL` and `fdAT`, subframe bounds checks, `DisposeOp` (`None`,
     `Background`, `Previous`), `BlendOp` (`Source`, `Over`), and explicit
     `ApngLimits` (dimensions, frame count, total decoded bytes).

2. **AVIF container & AV1 OBU pipeline in-tree (`rustic-codecs::avif`):**
   - Bounded safe-Rust ISO-BMFF box parser (`ftyp`, `meta`, `hdlr`, `pitm`,
     `iinf`/`infe`, `iloc`, `iprp`/`ipco`/`ipma`, `ispe`, `av1C`, `colr`
     `nclx`/`prof`/`rICC`, `pixi`, `idat`, `mdat`) with checked offsets, nesting
     depth limits, and box count budgets.
   - AV1 OBU header parser (`OBU_SEQUENCE_HEADER`, `OBU_FRAME_HEADER`,
     `OBU_FRAME`) extracting validated dimensions, bit depth (8/10/12), chroma
     subsampling, color primaries/transfer/matrix, and bounded payload slices
     for software or platform AV1 decode.

3. **HEIF/HEIC declined (`CodecFormatDecision::Declined`):**
   - HEIF/HEIC still images rely on HEVC (H.265), which is encumbered by
     overlapping patent pools incompatible with Rustic's AGPL-3.0-only open
     distribution and zero-patent-risk codec policy. None of Chrome or Firefox
     ship HEIF/HEIC on the open web; only Safari does via Apple's OS decoder.
   - `evaluate_image_format` returns `Declined` citing this ADR.

4. **JPEG XL declined for M11 (`CodecFormatDecision::Declined`):**
   - JPEG XL (`image/jxl`) is not shipped by default in all three reference
     engines (shipped in Safari only; absent in default stable Chrome and
     Firefox builds as of the pinned BCD snapshot). Implementing a full
     bounded safe-Rust JPEG XL decoder carries substantial attack-surface and
     maintenance cost without cross-engine parity demand.
   - `evaluate_image_format` returns `Declined` citing this ADR; revisit if
     Blink and Gecko ship JPEG XL by default.

## Alternatives considered

- **Linking `libheif` or `libjxl` via C FFI**: rejected because C decoders
  expand the `unsafe`/memory-safety attack surface inside media parsing and
  introduce patent/licensing obligations.
- **Silently returning generic parse errors for HEIF/JPEG XL**: rejected because
  `ROADMAP.md` §14 requires explicit, testable, ADR-backed policy decisions.

## Consequences

- PNG, APNG, JPEG, GIF, WebP, and AVIF are supported under explicit bounds and
  safe-Rust parsing.
- HEIF/HEIC and JPEG XL are recorded in both `rustic-codecs::avif::evaluate_image_format`
  and `tests/parity/bcd_snapshot.json` with a clear revisit trigger.

## Validation

- `crates/rustic-codecs/tests/m11_images.rs`: multi-frame APNG decode +
  dispose/blend + sequence/bounds rejection, synthetic AVIF ISO-BMFF + AV1 OBU
  parsing + malformed/budget rejection, and HEIF/JPEG XL policy assertions.

## Revisit trigger

Revisit JPEG XL if both Blink and Gecko enable `image/jxl` by default in stable
releases; revisit HEIF/HEIC only if HEVC patent encumbrances expire or an
explicit OS-delegated host policy is adopted.
