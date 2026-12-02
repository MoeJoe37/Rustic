# ADR 0115 — Hardware device APIs (WebUSB, WebBluetooth, WebHID, WebSerial, WebNFC) privacy decision

Date: 2026-12-02
Status: Accepted for M11

## Context

M11 requires an explicit, reviewed decision for each hardware-access web API:
WebUSB (`navigator.usb`), Web Bluetooth (`navigator.bluetooth`), WebHID
(`navigator.hid`), Web Serial (`navigator.serial`), and Web NFC (`NDEFReader`)
([ROADMAP.md](../ROADMAP.md#14-m11--web-platform-parity), `devices.hardware`).

None of these five APIs are shipped by all three reference engines (Firefox and
Safari explicitly decline all five due to security, firmware-exploitation, and
cross-site hardware-fingerprinting risks; Brave also disables or strictly gates
them by default). Rustic's product specification commits to Brave-comparable
security and privacy by default ([PRODUCT.md](../PRODUCT.md#brave-level-security-and-privacy-target)).

## Decision

1. **Declined by default in standard browsing (`HardwareApiPolicy::Disabled`):**
   - All five hardware APIs (`WebUsb`, `WebBluetooth`, `WebHid`, `WebSerial`,
     `WebNfc`) are **not exposed by default** (`navigator.usb === undefined`,
     `navigator.bluetooth === undefined`, `navigator.hid === undefined`,
     `navigator.serial === undefined`, `typeof NDEFReader === "undefined"`).
   - `rustic-engine::web_apps::HardwareDevicePolicy::default()` records every
     one of the five APIs as `HardwareApiDecision::DeclinedByDefault` citing
     this ADR, and `tests/parity/bcd_snapshot.json` maps all five to
     `devices.hardware` with `decision: "declined"`.

2. **Explicit opt-in boundary for enterprise/developer host profiles:**
   - `rustic-engine::web_apps` defines a typed, safe-Rust host boundary
     (`HardwareDevicePolicy`, `HardwareDeviceProvider` trait,
     `DefaultDenyHardwareProvider`) so embedders or enterprise/developer
     profiles that explicitly opt in to a specific API still enforce:
     1. `[SecureContext]` (HTTPS or loopback),
     2. Transient user activation,
     3. Explicit broker-mediated device-chooser prompt (`DefaultDenyHardwareProvider`
        fails closed when no trusted host chooser is attached).
   - In JS bindings (`rustic-bindings::page::devices`), `HardwareApiPolicy::BlockWithError`
     is also available for policy-verification testing, returning `SecurityError`
     on every request.

## Alternatives considered

- **Shipping all five APIs enabled by default (Chromium model)**: rejected
  because direct raw USB/HID/Serial/Bluetooth access from arbitrary web origins
  exposes device firmware vulnerabilities, bypasses OS driver isolation, and
  creates persistent hardware fingerprinting identifiers; both Gecko and WebKit
  decline them for the same reasons.
- **Omitting any host abstraction or policy record**: rejected because
  `ROADMAP.md` §14 requires every BCD feature to have an audited, testable
  decision and an explicit host boundary where enterprise opt-in is desired.

## Consequences

- Standard Rustic browsing preserves Brave/Firefox/Safari-grade hardware
  privacy and attack-surface minimization with zero unreviewed device access.
- `tools/parity_inventory.py` passes with zero unmapped features and verified
  ADR citations for all five hardware APIs.

## Validation

- `crates/rustic-engine/tests/m11_devices_conformance.rs`: verifies all five
  APIs are `DeclinedByDefault` citing ADR 0115, verifies opt-in still enforces
  secure context + transient user activation + fail-closed chooser, and audits
  all 9 device API surfaces.
- `crates/rustic-bindings/tests/m11_devices.rs`: verifies all five globals/
  properties are `undefined` by default and reject with `SecurityError` under
  `HardwareApiPolicy::BlockWithError`.
- `tools/parity_inventory.py --check`: verifies BCD entries for `api.USB`,
  `api.Bluetooth`, `api.HID`, `api.Serial`, and `api.NDEFReader` cite this ADR.

## Revisit trigger

Revisit per API only if a specific hardware API achieves cross-engine consensus
(Blink + Gecko + WebKit) with an OS-mediated, non-fingerprintable permission
model.
