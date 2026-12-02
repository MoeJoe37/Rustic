# M11 Completion Review — Web Platform Parity

Date: 2026-12-02
Milestone: **M11 — Web platform parity** (`30/30` capabilities complete = **100.00%**)
Whole-engine progress: **87.16%** (`207/246` capabilities complete, `4` in progress across `26` subsystems)

## Summary

M11 closes all 30 declared capabilities in `progress/catalog.json` (29 newly
delivered in four parallel engineering waves alongside previously completed
`css.modern`), in 100% safe Rust (`unsafe_code = "forbid"`), MSRV `1.85.0`,
with zero new external crates.io dependencies. Four architecture decision
records (`ADR 0112`–`0115`) document the proprietary CDM, image codec, GPU
process isolation, and hardware device API privacy boundaries.

## Delivered capabilities and evidence

| Wave | Capabilities | Primary code & ADRs | Verification |
| --- | --- | --- | --- |
| 1 — Web, Net, Storage & Parity | `web.performance`, `storage.filesystem`, `network.webtransport`, `release.inventory`, `release.interop` | `rustic-storage/src/opfs.rs`, `rustic-bindings/src/page/{performance,filesystem}.rs`, `rustic-net/src/webtransport.rs`, `tools/parity_inventory.py`, `tools/wpt_parity.py`, `tests/parity/{bcd_snapshot,wpt_reference}.json` | `rustic-bindings/tests/m11_web_storage.rs` (6), `rustic-storage` unit (6 OPFS/Buckets), `rustic-net/tests/webtransport.rs` (10), `tools/tests/test_parity.py` (12); 116/116 BCD features mapped (0 unmapped, 0 drift); 11/11 WPT dirs >= best engine (98.60%, 8,116/8,231) |
| 2 — Graphics | `graphics.color`, `graphics.images`, `graphics.webgl`, `graphics.webgpu`, `graphics.conformance` | `rustic-paint/src/color_management.rs`, `rustic-codecs/src/{apng,avif}.rs`, `rustic-raster/src/webgl.rs`, `rustic-gpu/src/webgpu.rs`, `rustic-bindings/src/page/{webgl,webgpu}.rs`, `ADR 0113`, `ADR 0114` | `rustic-paint/tests/color_management.rs` (7), `rustic-codecs/tests/m11_images.rs` (5), `rustic-raster` webgl unit (5), `rustic-bindings/tests/m11_webgl.rs` (4), `rustic-bindings/tests/m11_webgpu.rs` (2), `rustic-gpu/tests/m11_graphics_conformance.rs` (14) |
| 3 — Media & Real-Time | `media.pipeline`, `media.codecs`, `media.mse`, `media.eme`, `media.webaudio`, `media.webcodecs`, `media.capture`, `media.webrtc`, `media.conformance` | `rustic-codecs/src/media.rs`, `rustic-bindings/src/page/media.rs`, `rustic-net/src/webrtc.rs`, `ADR 0112` | `rustic-codecs/tests/m11_media.rs` (14), `rustic-bindings/tests/m11_media_audio.rs` (7), `rustic-net/tests/m11_webrtc_conformance.rs` (7) |
| 4 — Device & App APIs | `devices.credentials`, `devices.payments`, `devices.notifications`, `devices.sensors`, `devices.input`, `devices.share`, `devices.hardware`, `devices.speech`, `devices.apps`, `devices.conformance` | `rustic-net/src/webauthn.rs`, `rustic-engine/src/web_apps.rs`, `rustic-bindings/src/page/devices.rs`, `ADR 0115` | `rustic-net/tests/m11_webauthn.rs` (8), `rustic-engine/tests/m11_devices_conformance.rs` (13), `rustic-bindings/tests/m11_devices.rs` (6) |

## Architecture decisions recorded

- **[ADR 0112](../adr/0112-eme-clearkey-and-cdm-decision.md)**: W3C Clear Key
  (`org.w3.clearkey`) AES-128-CTR CENC implemented in safe Rust; proprietary
  CDMs (Widevine, PlayReady, FairPlay) explicitly vendor-gated (`NotSupportedError`).
- **[ADR 0113](../adr/0113-image-codecs-avif-apng-heif-jxl.md)**: APNG and AVIF
  supported in safe Rust; HEIF/HEIC (HEVC patent encumbrance) and JPEG XL
  (single-engine ecosystem status) declined with revisit triggers.
- **[ADR 0114](../adr/0114-webgl-webgpu-gpu-process-isolation.md)**: WebGL 1/2
  GLSL ES → WGSL translation and WebGPU/WGSL validation kept across the
  sandboxed GPU process boundary (`rustic-bindings` never links `rustic-gpu`).
- **[ADR 0115](../adr/0115-hardware-device-apis-privacy.md)**: WebUSB, Web
  Bluetooth, WebHID, Web Serial, and Web NFC declined by default (`undefined`
  in standard browsing) matching Brave/Gecko/WebKit privacy defaults, with an
  explicit opt-in secure-context + user-activation + device-chooser host
  boundary.

## Platform and hardware honesty notes

Per `ROADMAP.md` §14 and `ADR 0067`:

- **Mobile device runs (Android / iOS)**: Physical device and simulator
  acceptance for media playback, WebRTC capture, passkeys, and push remains
  tracked in **M14** (`ADR 0067`); compile-checks across all 7 mobile targets
  and the Android isolated-renderer emulator job remain enforced in CI.
- **Physical OS hardware peripherals & licensed OS codecs**: Hardware video
  decode (`H.264`/`HEVC`/`AAC` via Media Foundation / VideoToolbox / VA-API /
  V4L2 / MediaCodec), physical camera/microphone capture, roaming FIDO2
  authenticators, and OS notification daemons are cleanly abstracted behind
  typed safe-Rust traits (`PlatformVideoDecoder`, `PlatformAudioDecoder`,
  `CapturePermissionPrompt`, `AuthenticatorProvider`, `HardwareDeviceProvider`)
  and verified deterministically on headless CI runners; end-to-end physical
  hardware acceptance belongs to **M13** desktop 1.0 and **M14** mobile 1.0.
- **Debt schedule**: Remaining pre-1.0 standards-tail entries previously parked
  on M11 in `docs/TECH_DEBT.md` were rescheduled onto the M13 pre-1.0 polish
  row so no open entries sit on a closed milestone.

## Next milestone

**M12 — Performance leadership** ([ROADMAP.md §15](../ROADMAP.md#15-m12--performance-leadership)).
