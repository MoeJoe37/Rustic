//! M11 Device & App APIs bindings:
//! - Credentials / WebAuthn (`devices.credentials`): `navigator.credentials`,
//!   `PublicKeyCredential`, `PasswordCredential`, `FederatedCredential`
//! - Payments (`devices.payments`): `PaymentRequest`, `PaymentResponse`
//! - Notifications, Push & Badging (`devices.notifications`): `Notification`,
//!   `PushManager`, `PushSubscription`, `navigator.setAppBadge`,
//!   `navigator.clearAppBadge`
//! - Geolocation & Sensors (`devices.sensors`): `navigator.geolocation`,
//!   `DeviceOrientationEvent`, `DeviceMotionEvent`, `Sensor`, `Accelerometer`,
//!   `Gyroscope`, `Magnetometer`, `LinearAccelerationSensor`, `GravitySensor`
//! - Input & Locks (`devices.input`): `navigator.getGamepads`, `Gamepad`,
//!   `Element.requestPointerLock`, `document.exitPointerLock`,
//!   `document.pointerLockElement`, `navigator.keyboard`, `navigator.wakeLock`,
//!   `WakeLockSentinel`
//! - Clipboard, Web Share & File Handling (`devices.share`):
//!   `navigator.clipboard`, `ClipboardItem`, `navigator.canShare`,
//!   `navigator.share`, `window.launchQueue`, `LaunchParams`
//! - Hardware APIs Privacy Policy (`devices.hardware`): Brave-comparable
//!   default-off policy for `navigator.usb`, `navigator.bluetooth`,
//!   `navigator.hid`, `navigator.serial`, and `NDEFReader` (ADR 0115)
//! - Web Speech (`devices.speech`): `SpeechSynthesisUtterance`,
//!   `window.speechSynthesis`, `SpeechRecognition`
//! - Installable Web Apps (`devices.apps`): `navigator.windowControlsOverlay`,
//!   `BeforeInstallPromptEvent`

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rustic_dom::NodeId;
use rustic_js::runtime::{
    Abrupt, Agent, ErrorKind, HostRoot, JsResult, NativeFn, ObjectId, PropertyDescriptor,
    PropertyKey, Value,
};

use crate::dom_exception;
use crate::webidl::{DomStringConversion, coerce_string, to_dom_string};

use super::events::{self, define_method, with_root};
use super::{
    activation, blob, dom_rect, element_handle, illegal_constructor, install_interface, privacy,
    prototype, required_arg, with_page, with_tree_read, wrap_existing_node,
};

// ---------------------------------------------------------------------------
// Interface names
// ---------------------------------------------------------------------------

const CREDENTIALS_CONTAINER: &str = "CredentialsContainer";
const CREDENTIAL: &str = "Credential";
const PUBLIC_KEY_CREDENTIAL: &str = "PublicKeyCredential";
const PASSWORD_CREDENTIAL: &str = "PasswordCredential";
const FEDERATED_CREDENTIAL: &str = "FederatedCredential";

const PAYMENT_REQUEST: &str = "PaymentRequest";
const PAYMENT_RESPONSE: &str = "PaymentResponse";

const NOTIFICATION: &str = "Notification";
const PUSH_MANAGER: &str = "PushManager";
const PUSH_SUBSCRIPTION: &str = "PushSubscription";

const GEOLOCATION: &str = "Geolocation";
const GEOLOCATION_POSITION: &str = "GeolocationPosition";
const GEOLOCATION_COORDINATES: &str = "GeolocationCoordinates";
const GEOLOCATION_POSITION_ERROR: &str = "GeolocationPositionError";

const DEVICE_ORIENTATION_EVENT: &str = "DeviceOrientationEvent";
const DEVICE_MOTION_EVENT: &str = "DeviceMotionEvent";

const SENSOR: &str = "Sensor";
const ACCELEROMETER: &str = "Accelerometer";
const GYROSCOPE: &str = "Gyroscope";
const MAGNETOMETER: &str = "Magnetometer";
const LINEAR_ACCELERATION_SENSOR: &str = "LinearAccelerationSensor";
const GRAVITY_SENSOR: &str = "GravitySensor";

const GAMEPAD: &str = "Gamepad";
const KEYBOARD: &str = "Keyboard";
const WAKE_LOCK: &str = "WakeLock";
const WAKE_LOCK_SENTINEL: &str = "WakeLockSentinel";

const CLIPBOARD: &str = "Clipboard";
const CLIPBOARD_ITEM: &str = "ClipboardItem";
const LAUNCH_QUEUE: &str = "LaunchQueue";
const LAUNCH_PARAMS: &str = "LaunchParams";

const NDEF_READER: &str = "NDEFReader";

const SPEECH_SYNTHESIS: &str = "SpeechSynthesis";
const SPEECH_SYNTHESIS_UTTERANCE: &str = "SpeechSynthesisUtterance";
const SPEECH_RECOGNITION: &str = "SpeechRecognition";

const WINDOW_CONTROLS_OVERLAY: &str = "WindowControlsOverlay";
const BEFORE_INSTALL_PROMPT_EVENT: &str = "BeforeInstallPromptEvent";

// ---------------------------------------------------------------------------
// Bounds & privacy constants
// ---------------------------------------------------------------------------

const MAX_PASSKEYS: usize = 64;
const MAX_STORED_CREDENTIALS: usize = 64;
const MAX_WEBAUTHN_BYTES: usize = 4096;
const MAX_PAYMENT_METHODS: usize = 32;
const MAX_PAYMENT_DISPLAY_ITEMS: usize = 128;
const MAX_NOTIFICATIONS: usize = 64;
const MAX_NOTIFICATION_TEXT: usize = 4096;
const MAX_PUSH_SUBSCRIPTIONS: usize = 16;
const MAX_GEO_WATCHES: usize = 64;
const MAX_SENSORS: usize = 64;
/// Privacy cap for Generic Sensor frequency (60 Hz).
pub const MAX_SENSOR_FREQUENCY_HZ: f64 = 60.0;
const MAX_GAMEPADS: usize = 4;
const MAX_LOCKED_KEYS: usize = 64;
const MAX_WAKE_LOCKS: usize = 32;
const MAX_CLIPBOARD_ITEMS: usize = 16;
const MAX_CLIPBOARD_TYPES: usize = 16;
const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;
const MAX_SHARE_TEXT: usize = 65_536;
const MAX_LAUNCH_QUEUE: usize = 16;
const MAX_SPEECH_TEXT: usize = 32_768;
const MAX_SPEECH_QUEUE: usize = 64;

// ---------------------------------------------------------------------------
// Public host configuration & inspection types
// ---------------------------------------------------------------------------

/// Privacy policy for high-risk hardware APIs (`navigator.usb`,
/// `navigator.bluetooth`, `navigator.hid`, `navigator.serial`, `NDEFReader`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HardwareApiPolicy {
    /// Brave-comparable default: hardware APIs are completely unexposed
    /// (`undefined`) in standard browsing contexts (ADR 0115).
    #[default]
    Disabled,
    /// Opt-in policy testing mode: surfaces exist and reject requests with
    /// `SecurityError`.
    BlockWithError,
}

/// Notification and push permission state for a page.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum NotificationPermission {
    /// No decision yet (`"default"` / Push `"prompt"`).
    #[default]
    Default,
    /// Explicitly granted (`"granted"`).
    Granted,
    /// Explicitly denied (`"denied"`).
    Denied,
}

impl NotificationPermission {
    fn as_notification_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Granted => "granted",
            Self::Denied => "denied",
        }
    }

    fn as_push_str(self) -> &'static str {
        match self {
            Self::Default => "prompt",
            Self::Granted => "granted",
            Self::Denied => "denied",
        }
    }
}

/// Current app badge state set via `navigator.setAppBadge` / `clearAppBadge`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AppBadgeState {
    /// No badge is displayed.
    #[default]
    None,
    /// Indeterminate flag badge (`setAppBadge()` with no argument).
    Flag,
    /// Explicit numeric badge (`setAppBadge(n)` where `n > 0`).
    Count(u64),
}

/// Mock geolocation coordinates injected by the host for deterministic tests.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MockGeolocationPosition {
    /// Latitude in decimal degrees.
    pub latitude: f64,
    /// Longitude in decimal degrees.
    pub longitude: f64,
    /// Optional altitude in meters.
    pub altitude: Option<f64>,
    /// Accuracy of latitude/longitude in meters.
    pub accuracy: f64,
    /// Optional altitude accuracy in meters.
    pub altitude_accuracy: Option<f64>,
    /// Optional heading in degrees.
    pub heading: Option<f64>,
    /// Optional speed in meters/second.
    pub speed: Option<f64>,
    /// Timestamp in milliseconds since epoch.
    pub timestamp: f64,
}

/// A mock gamepad button snapshot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MockGamepadButton {
    /// Whether the button is currently pressed.
    pub pressed: bool,
    /// Whether the button is currently touched.
    pub touched: bool,
    /// Analog value in `[0.0, 1.0]`.
    pub value: f64,
}

/// A mock gamepad snapshot injected by the host.
#[derive(Clone, Debug, PartialEq)]
pub struct MockGamepad {
    /// Device identifier string.
    pub id: String,
    /// Gamepad slot index.
    pub index: u32,
    /// Whether the gamepad is connected.
    pub connected: bool,
    /// Mapping layout name (e.g. `"standard"`).
    pub mapping: String,
    /// Snapshot timestamp in milliseconds.
    pub timestamp: f64,
    /// Button snapshots.
    pub buttons: Vec<MockGamepadButton>,
    /// Axis values in `[-1.0, 1.0]`.
    pub axes: Vec<f64>,
}

/// Recorded Web Share payload from `navigator.share(data)`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ShareRecord {
    /// Shared title, if provided.
    pub title: Option<String>,
    /// Shared text, if provided.
    pub text: Option<String>,
    /// Shared URL, if provided.
    pub url: Option<String>,
}

// ---------------------------------------------------------------------------
// Per-page DevicesState
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct PasskeyRecord {
    id: String,
    raw_id: Vec<u8>,
    rp_id: String,
    user_handle: Vec<u8>,
    sign_count: u32,
}

#[derive(Clone, Debug)]
enum StoredCredential {
    Password {
        id: String,
        password: String,
        name: String,
        icon_url: String,
    },
    Federated {
        id: String,
        provider: String,
        name: String,
        icon_url: String,
    },
}

#[derive(Clone, Debug)]
struct StoredClipboardEntry {
    mime_type: String,
    bytes: Vec<u8>,
}

#[derive(Clone, Debug)]
struct StoredClipboardItem {
    entries: Vec<StoredClipboardEntry>,
    presentation_style: String,
}

#[derive(Clone, Debug)]
struct LaunchRecord {
    target_url: Option<String>,
    files: Vec<String>,
}

#[derive(Clone, Debug)]
struct ActiveNotification {
    id: u64,
    tag: String,
}

#[derive(Clone, Debug)]
struct PushSubRecord {
    endpoint: String,
    p256dh: String,
    auth: String,
}

/// Per-page state for all M11 Device & App APIs.
#[derive(Debug, Default)]
pub(super) struct DevicesState {
    // Cached singleton JS objects (with HostRoots)
    credentials_obj: RefCell<Option<(Value, HostRoot)>>,
    geolocation_obj: RefCell<Option<(Value, HostRoot)>>,
    keyboard_obj: RefCell<Option<(Value, HostRoot)>>,
    wake_lock_obj: RefCell<Option<(Value, HostRoot)>>,
    clipboard_obj: RefCell<Option<(Value, HostRoot)>>,
    launch_queue_obj: RefCell<Option<(Value, HostRoot)>>,
    speech_synthesis_obj: RefCell<Option<(Value, HostRoot)>>,
    window_controls_overlay_obj: RefCell<Option<(Value, HostRoot)>>,
    push_manager_obj: RefCell<Option<(Value, HostRoot)>>,

    // Credentials / WebAuthn
    passkeys: RefCell<Vec<PasskeyRecord>>,
    stored_credentials: RefCell<Vec<StoredCredential>>,
    next_credential_seq: Cell<u64>,
    prevent_silent_access: Cell<bool>,

    // Payments
    next_payment_seq: Cell<u64>,

    // Notifications, Push & Badging
    notification_permission: Cell<NotificationPermission>,
    notifications: RefCell<Vec<ActiveNotification>>,
    next_notification_id: Cell<u64>,
    push_subscription: RefCell<Option<PushSubRecord>>,
    next_push_seq: Cell<u64>,
    app_badge: Cell<AppBadgeState>,

    // Geolocation & Sensors
    geolocation_permission: Cell<bool>,
    mock_geolocation: RefCell<Option<MockGeolocationPosition>>,
    geo_watches: RefCell<Vec<u32>>,
    next_geo_watch_id: Cell<u32>,
    sensor_permission: Cell<bool>,
    mock_sensor_reading: Cell<[f64; 3]>,
    active_sensor_count: Cell<usize>,
    last_sensor_frequency: Cell<Option<f64>>,

    // Input & Locks
    mock_gamepads: RefCell<Vec<MockGamepad>>,
    pointer_lock_element: Cell<Option<NodeId>>,
    locked_keys: RefCell<Vec<String>>,
    active_wake_locks: Cell<usize>,

    // Clipboard, Web Share & File Handling
    clipboard_read_permission: Cell<bool>,
    clipboard_write_permission: Cell<bool>,
    clipboard_items: RefCell<Vec<StoredClipboardItem>>,
    last_shared: RefCell<Option<ShareRecord>>,
    launch_queue: RefCell<Vec<LaunchRecord>>,
    launch_consumer: RefCell<Option<(Value, HostRoot)>>,

    // Hardware API policy
    hardware_policy: Cell<HardwareApiPolicy>,

    // Web Speech
    speech_queue: RefCell<Vec<String>>,
    speech_speaking: Cell<bool>,
    speech_paused: Cell<bool>,
    speech_recognition_permission: Cell<bool>,

    // Installable Web Apps
    wco_visible: Cell<bool>,
    wco_rect: Cell<[f64; 4]>,
    install_prompt_accepted: Cell<bool>,
}

// ---------------------------------------------------------------------------
// Public host helpers
// ---------------------------------------------------------------------------

/// Configure the hardware API privacy policy on the active page.
pub fn set_hardware_api_policy(agent: &mut Agent, policy: HardwareApiPolicy) -> JsResult<()> {
    with_page(agent, |_, page| {
        page.devices.hardware_policy.set(policy);
        Ok(())
    })?;
    apply_hardware_policy_surfaces(agent, policy)
}

/// Configure `Notification.permission` and `PushManager.permissionState`.
pub fn set_notification_permission(
    agent: &mut Agent,
    permission: NotificationPermission,
) -> JsResult<()> {
    with_page(agent, |_, page| {
        page.devices.notification_permission.set(permission);
        Ok(())
    })
}

/// Inspect the current app badge state set by `navigator.setAppBadge`.
pub fn app_badge(agent: &mut Agent) -> JsResult<AppBadgeState> {
    with_page(agent, |_, page| Ok(page.devices.app_badge.get()))
}

/// Configure whether geolocation requests are granted on the active page.
pub fn set_geolocation_permission(agent: &mut Agent, granted: bool) -> JsResult<()> {
    with_page(agent, |_, page| {
        page.devices.geolocation_permission.set(granted);
        Ok(())
    })
}

/// Inject or clear a deterministic mock geolocation position.
pub fn set_mock_geolocation_position(
    agent: &mut Agent,
    position: Option<MockGeolocationPosition>,
) -> JsResult<()> {
    with_page(agent, |_, page| {
        *page.devices.mock_geolocation.borrow_mut() = position;
        Ok(())
    })
}

/// Configure whether Generic Sensor API `start()` calls are granted.
pub fn set_sensor_permission(agent: &mut Agent, granted: bool) -> JsResult<()> {
    with_page(agent, |_, page| {
        page.devices.sensor_permission.set(granted);
        Ok(())
    })
}

/// Inject deterministic `[x, y, z]` readings for Generic Sensor instances.
pub fn set_mock_sensor_reading(agent: &mut Agent, x: f64, y: f64, z: f64) -> JsResult<()> {
    with_page(agent, |_, page| {
        page.devices.mock_sensor_reading.set([x, y, z]);
        Ok(())
    })
}

/// Return the privacy-clamped frequency (Hz) of the most recently constructed sensor.
pub fn last_sensor_frequency(agent: &mut Agent) -> JsResult<Option<f64>> {
    with_page(agent, |_, page| {
        Ok(page.devices.last_sensor_frequency.get())
    })
}

/// Inject mock gamepads returned by `navigator.getGamepads()`.
pub fn set_mock_gamepads(agent: &mut Agent, mut gamepads: Vec<MockGamepad>) -> JsResult<()> {
    gamepads.truncate(MAX_GAMEPADS);
    with_page(agent, |_, page| {
        *page.devices.mock_gamepads.borrow_mut() = gamepads;
        Ok(())
    })
}

/// Configure clipboard read and write permissions on the active page.
pub fn set_clipboard_permission(agent: &mut Agent, read: bool, write: bool) -> JsResult<()> {
    with_page(agent, |_, page| {
        page.devices.clipboard_read_permission.set(read);
        page.devices.clipboard_write_permission.set(write);
        Ok(())
    })
}

/// Return the most recent Web Share payload accepted by `navigator.share()`.
pub fn last_shared(agent: &mut Agent) -> JsResult<Option<ShareRecord>> {
    with_page(agent, |_, page| {
        Ok(page.devices.last_shared.borrow().clone())
    })
}

/// Enqueue launch parameters into `window.launchQueue` (delivering immediately
/// if a consumer callback has already been registered).
pub fn enqueue_launch_params(
    agent: &mut Agent,
    target_url: Option<String>,
    files: Vec<String>,
) -> JsResult<()> {
    let record = LaunchRecord { target_url, files };
    let consumer = with_page(agent, |_, page| {
        if let Some((cb, _)) = page.devices.launch_consumer.borrow().as_ref() {
            return Ok(Some(*cb));
        }
        let mut q = page.devices.launch_queue.borrow_mut();
        if q.len() < MAX_LAUNCH_QUEUE {
            q.push(record.clone());
        }
        Ok(None)
    })?;
    if let Some(cb) = consumer {
        let params = make_launch_params(agent, &record)?;
        let _ = agent.call(cb, Value::UNDEFINED, &[params])?;
    }
    Ok(())
}

/// Configure whether `SpeechRecognition.start()` is permitted on the active page.
pub fn set_speech_recognition_permission(agent: &mut Agent, granted: bool) -> JsResult<()> {
    with_page(agent, |_, page| {
        page.devices.speech_recognition_permission.set(granted);
        Ok(())
    })
}

/// Configure `navigator.windowControlsOverlay` visibility and titlebar area rect.
pub fn set_window_controls_overlay(
    agent: &mut Agent,
    visible: bool,
    rect: [f64; 4],
) -> JsResult<()> {
    with_page(agent, |_, page| {
        page.devices.wco_visible.set(visible);
        page.devices.wco_rect.set(rect);
        Ok(())
    })
}

/// Configure whether `BeforeInstallPromptEvent.prompt()` resolves to `"accepted"`
/// (`true`) or `"dismissed"` (`false`).
pub fn set_install_prompt_outcome(agent: &mut Agent, accepted: bool) -> JsResult<()> {
    with_page(agent, |_, page| {
        page.devices.install_prompt_accepted.set(accepted);
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Installation
// ---------------------------------------------------------------------------

/// Install all M11 Device & App API interfaces and properties on the page realm.
pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_credentials(agent)?;
    install_payments(agent)?;
    install_notifications_and_push(agent)?;
    install_geolocation_and_sensors(agent)?;
    install_input_and_locks(agent)?;
    install_clipboard_share_and_launch(agent)?;
    // Hardware APIs are intentionally NOT exposed by default (ADR 0115).
    install_speech(agent)?;
    install_apps(agent)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Shared JS helpers
// ---------------------------------------------------------------------------

fn define_getter(
    agent: &mut Agent,
    target: ObjectId,
    name: &str,
    getter: NativeFn,
) -> JsResult<()> {
    let get = Value::object(agent.new_native_function(getter, &format!("get {name}"), 0)?);
    let key = agent.heap.key(name)?;
    agent.define_property_or_throw(
        target,
        key,
        PropertyDescriptor::accessor(get, Value::UNDEFINED, true, true),
    )
}

fn define_accessor(
    agent: &mut Agent,
    target: ObjectId,
    name: &str,
    getter: NativeFn,
    setter: NativeFn,
) -> JsResult<()> {
    let get = Value::object(agent.new_native_function(getter, &format!("get {name}"), 0)?);
    let set = Value::object(agent.new_native_function(setter, &format!("set {name}"), 1)?);
    let key = agent.heap.key(name)?;
    agent.define_property_or_throw(
        target,
        key,
        PropertyDescriptor::accessor(get, set, true, true),
    )
}

fn define_const_number(
    agent: &mut Agent,
    target: ObjectId,
    name: &str,
    value: f64,
) -> JsResult<()> {
    let key = agent.heap.key(name)?;
    agent.define_property_or_throw(
        target,
        key,
        PropertyDescriptor::data_with(Value::number(value), false, true, false),
    )
}

fn constructor_of(agent: &mut Agent, interface: &'static str) -> JsResult<ObjectId> {
    let proto = prototype(agent, interface)?;
    let key = agent.heap.key("constructor")?;
    agent
        .get(proto, key)?
        .as_object()
        .ok_or_else(|| agent.throw(ErrorKind::TypeError, "missing interface constructor"))
}

fn rejected_dom_exception(agent: &mut Agent, name: &str, message: &str) -> JsResult<Value> {
    let err = dom_exception::new(agent, name, message)?;
    agent.promise_rejected_with(err).map(Value::object)
}

fn rejected_type_error(agent: &mut Agent, message: &str) -> JsResult<Value> {
    let err = match agent.type_error::<()>(message) {
        Err(Abrupt::Throw(v)) => v,
        Err(other) => return Err(other),
        Ok(()) => unreachable!("type_error always throws"),
    };
    agent.promise_rejected_with(err).map(Value::object)
}

fn throw_dom_exception<T>(agent: &mut Agent, name: &str, message: &str) -> JsResult<T> {
    let err = dom_exception::new(agent, name, message)?;
    Err(Abrupt::Throw(err))
}

fn range_error<T>(agent: &mut Agent, msg: &str) -> JsResult<T> {
    Err(agent.throw(ErrorKind::RangeError, msg))
}

fn to_lossy(agent: &mut Agent, value: Value) -> JsResult<String> {
    let s = to_dom_string(agent, value, DomStringConversion::Default)?;
    Ok(String::from_utf16_lossy(s.as_units()))
}

fn opt_prop(agent: &mut Agent, obj: ObjectId, name: &str) -> JsResult<Value> {
    let key = agent.heap.key(name)?;
    agent.get(obj, key)
}

fn set_data_prop(agent: &mut Agent, obj: ObjectId, name: &str, value: Value) -> JsResult<()> {
    let key = agent.heap.key(name)?;
    agent.create_data_property_or_throw(obj, key, value)
}

fn require_navigator(agent: &mut Agent, this: Value) -> JsResult<()> {
    with_page(agent, |agent, page| {
        if this == page.navigator.0 {
            Ok(())
        } else {
            agent.type_error("expected a Navigator receiver")
        }
    })
}

fn extract_buffer_bytes(agent: &mut Agent, val: Value, max_len: usize) -> JsResult<Vec<u8>> {
    let source = agent.web_buffer_source(val)?;
    let out = {
        let bytes = agent.web_buffer_bytes(source);
        if bytes.len() > max_len {
            None
        } else {
            Some(bytes.to_vec())
        }
    };
    match out {
        Some(v) => Ok(v),
        None => range_error(agent, "buffer exceeds maximum allowed length"),
    }
}

fn encode_base64url(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        }
    }
    out
}

fn simple_hash_bytes(parts: &[&[u8]]) -> [u8; 32] {
    // Deterministic non-cryptographic mixing for self-contained virtual
    // credential/signature artifacts without external dependencies.
    let mut state: [u64; 4] = [
        0x243F_6A88_85A3_08D3,
        0x1319_8A2E_0370_7344,
        0xA409_3822_299F_31D0,
        0x082E_FA98_EC4E_6C89,
    ];
    for part in parts {
        for &b in *part {
            state[0] = state[0].wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(b);
            state[1] = state[1].rotate_left(13).wrapping_add(state[0]);
            state[2] = state[2].wrapping_mul(0xBF58_476D_1CE4_E5B9) ^ state[1];
            state[3] = state[3].rotate_right(7).wrapping_add(state[2]);
        }
        state[0] ^= 0xFF;
    }
    let mut out = [0u8; 32];
    for (i, word) in state.iter().enumerate() {
        out[i * 8..(i + 1) * 8].copy_from_slice(&word.to_le_bytes());
    }
    out
}

// ===========================================================================
// 1. Credentials / WebAuthn (`devices.credentials`)
// ===========================================================================

struct CredentialState {
    id: String,
    cred_type: String,
    // PasswordCredential / FederatedCredential fields
    password: Option<String>,
    provider: Option<String>,
    name: String,
    icon_url: String,
    // PublicKeyCredential fields
    raw_id: Vec<u8>,
    authenticator_attachment: Option<String>,
    client_data_json: Vec<u8>,
    attestation_object: Option<Vec<u8>>,
    authenticator_data: Option<Vec<u8>>,
    signature: Option<Vec<u8>>,
    user_handle: Option<Vec<u8>>,
}

fn install_credentials(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        CREDENTIAL,
        None,
        illegal_constructor,
        0,
        &[("id", "get id", cred_id), ("type", "get type", cred_type)],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        PUBLIC_KEY_CREDENTIAL,
        Some(CREDENTIAL),
        illegal_constructor,
        0,
        &[
            ("rawId", "get rawId", pk_cred_raw_id),
            ("response", "get response", pk_cred_response),
            (
                "authenticatorAttachment",
                "get authenticatorAttachment",
                pk_cred_attachment,
            ),
        ],
        |agent, proto| {
            define_method(
                agent,
                proto,
                "getClientExtensionResults",
                pk_cred_ext_results,
                0,
            )
        },
    )?;

    let pk_ctor = constructor_of(agent, PUBLIC_KEY_CREDENTIAL)?;
    define_method(
        agent,
        pk_ctor,
        "isUserVerifyingPlatformAuthenticatorAvailable",
        pk_is_uvpaa,
        0,
    )?;
    define_method(
        agent,
        pk_ctor,
        "isConditionalMediationAvailable",
        pk_is_conditional_mediation,
        0,
    )?;

    install_interface(
        agent,
        PASSWORD_CREDENTIAL,
        Some(CREDENTIAL),
        construct_password_credential,
        1,
        &[
            ("password", "get password", password_cred_password),
            ("name", "get name", cred_name),
            ("iconURL", "get iconURL", cred_icon_url),
        ],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        FEDERATED_CREDENTIAL,
        Some(CREDENTIAL),
        construct_federated_credential,
        1,
        &[
            ("provider", "get provider", federated_cred_provider),
            ("name", "get name", cred_name),
            ("iconURL", "get iconURL", cred_icon_url),
        ],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        CREDENTIALS_CONTAINER,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "create", credentials_create, 0)?;
            define_method(agent, proto, "get", credentials_get, 0)?;
            define_method(agent, proto, "store", credentials_store, 1)?;
            define_method(
                agent,
                proto,
                "preventSilentAccess",
                credentials_prevent_silent,
                0,
            )
        },
    )?;

    if let Some(nav_proto) = agent.host_interface_prototype("Navigator") {
        define_getter(
            agent,
            nav_proto,
            "credentials",
            navigator_credentials_getter,
        )?;
    }
    Ok(())
}

fn navigator_credentials_getter(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    let gated = with_page(agent, |_, page| {
        Ok(privacy::should_gate_secure_context_member(page))
    })?;
    if gated {
        return Ok(Value::UNDEFINED);
    }
    if let Some(existing) = with_page(agent, |_, page| {
        Ok(page.devices.credentials_obj.borrow().map(|(v, _)| v))
    })? {
        return Ok(existing);
    }
    let proto = prototype(agent, CREDENTIALS_CONTAINER)?;
    let obj = Value::object(agent.new_object_with(Some(proto))?);
    let root = agent.root(obj)?;
    with_page(agent, |_, page| {
        *page.devices.credentials_obj.borrow_mut() = Some((obj, root));
        Ok(())
    })?;
    Ok(obj)
}

fn cred_state(agent: &mut Agent, this: Value) -> JsResult<Rc<CredentialState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a Credential receiver");
    };
    match agent.host_state::<CredentialState>(obj, CREDENTIAL) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a Credential receiver"),
    }
}

fn cred_id(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = cred_state(agent, this)?;
    agent.string(&s.id)
}

fn cred_type(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = cred_state(agent, this)?;
    agent.string(&s.cred_type)
}

fn cred_name(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = cred_state(agent, this)?;
    agent.string(&s.name)
}

fn cred_icon_url(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = cred_state(agent, this)?;
    agent.string(&s.icon_url)
}

fn password_cred_password(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = cred_state(agent, this)?;
    match &s.password {
        Some(p) => agent.string(p),
        None => agent.type_error("expected a PasswordCredential receiver"),
    }
}

fn federated_cred_provider(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = cred_state(agent, this)?;
    match &s.provider {
        Some(p) => agent.string(p),
        None => agent.type_error("expected a FederatedCredential receiver"),
    }
}

fn pk_cred_raw_id(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = cred_state(agent, this)?;
    if s.cred_type != "public-key" {
        return agent.type_error("expected a PublicKeyCredential receiver");
    }
    let owner = agent.intrinsics.global;
    agent.new_web_array_buffer(owner, &s.raw_id)
}

fn pk_cred_attachment(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = cred_state(agent, this)?;
    match &s.authenticator_attachment {
        Some(att) => agent.string(att),
        None => Ok(Value::NULL),
    }
}

fn pk_cred_response(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = cred_state(agent, this)?;
    if s.cred_type != "public-key" {
        return agent.type_error("expected a PublicKeyCredential receiver");
    }
    let resp = agent.new_object()?;
    let owner = agent.intrinsics.global;
    let cdj = agent.new_web_array_buffer(owner, &s.client_data_json)?;
    set_data_prop(agent, resp, "clientDataJSON", cdj)?;
    if let Some(ref att) = s.attestation_object {
        let ab = agent.new_web_array_buffer(owner, att)?;
        set_data_prop(agent, resp, "attestationObject", ab)?;
        define_method(agent, resp, "getTransports", pk_get_transports, 0)?;
    }
    if let Some(ref auth_data) = s.authenticator_data {
        let ab = agent.new_web_array_buffer(owner, auth_data)?;
        set_data_prop(agent, resp, "authenticatorData", ab)?;
    }
    if let Some(ref sig) = s.signature {
        let ab = agent.new_web_array_buffer(owner, sig)?;
        set_data_prop(agent, resp, "signature", ab)?;
    }
    if let Some(ref uh) = s.user_handle {
        let ab = agent.new_web_array_buffer(owner, uh)?;
        set_data_prop(agent, resp, "userHandle", ab)?;
    }
    Ok(Value::object(resp))
}

fn pk_get_transports(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let arr = agent.new_array()?;
    let k0 = agent.heap.key("0")?;
    let v0 = agent.string("internal")?;
    agent.create_data_property_or_throw(arr, k0, v0)?;
    Ok(Value::object(arr))
}

fn pk_cred_ext_results(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = cred_state(agent, this)?;
    Ok(Value::object(agent.new_object()?))
}

fn pk_is_uvpaa(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    agent.promise_resolved_with(Value::TRUE).map(Value::object)
}

fn pk_is_conditional_mediation(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    agent.promise_resolved_with(Value::FALSE).map(Value::object)
}

fn construct_password_credential(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("PasswordCredential requires new");
    };
    let data = required_arg(agent, args, 0)?;
    let Some(obj) = data.as_object() else {
        return agent.type_error("PasswordCredentialData must be an object");
    };
    let id_v = opt_prop(agent, obj, "id")?;
    let pw_v = opt_prop(agent, obj, "password")?;
    if id_v.is_nullish() || pw_v.is_nullish() {
        return agent.type_error("PasswordCredential requires id and password");
    }
    let id = to_lossy(agent, id_v)?;
    let password = to_lossy(agent, pw_v)?;
    let name_v = opt_prop(agent, obj, "name")?;
    let name = if name_v.is_nullish() {
        String::new()
    } else {
        to_lossy(agent, name_v)?
    };
    let icon_v = opt_prop(agent, obj, "iconURL")?;
    let icon_url = if icon_v.is_nullish() {
        String::new()
    } else {
        to_lossy(agent, icon_v)?
    };
    let proto = agent.host_prototype_from_new_target(PASSWORD_CREDENTIAL, new_target)?;
    let state = CredentialState {
        id,
        cred_type: "password".to_owned(),
        password: Some(password),
        provider: None,
        name,
        icon_url,
        raw_id: Vec::new(),
        authenticator_attachment: None,
        client_data_json: Vec::new(),
        attestation_object: None,
        authenticator_data: None,
        signature: None,
        user_handle: None,
    };
    let inst = agent.new_host_state(CREDENTIAL, proto, state, 0)?;
    Ok(Value::object(inst))
}

fn construct_federated_credential(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("FederatedCredential requires new");
    };
    let data = required_arg(agent, args, 0)?;
    let Some(obj) = data.as_object() else {
        return agent.type_error("FederatedCredentialInit must be an object");
    };
    let id_v = opt_prop(agent, obj, "id")?;
    let prov_v = opt_prop(agent, obj, "provider")?;
    if id_v.is_nullish() || prov_v.is_nullish() {
        return agent.type_error("FederatedCredential requires id and provider");
    }
    let id = to_lossy(agent, id_v)?;
    let provider = to_lossy(agent, prov_v)?;
    let name_v = opt_prop(agent, obj, "name")?;
    let name = if name_v.is_nullish() {
        String::new()
    } else {
        to_lossy(agent, name_v)?
    };
    let icon_v = opt_prop(agent, obj, "iconURL")?;
    let icon_url = if icon_v.is_nullish() {
        String::new()
    } else {
        to_lossy(agent, icon_v)?
    };
    let proto = agent.host_prototype_from_new_target(FEDERATED_CREDENTIAL, new_target)?;
    let state = CredentialState {
        id,
        cred_type: "federated".to_owned(),
        password: None,
        provider: Some(provider),
        name,
        icon_url,
        raw_id: Vec::new(),
        authenticator_attachment: None,
        client_data_json: Vec::new(),
        attestation_object: None,
        authenticator_data: None,
        signature: None,
        user_handle: None,
    };
    let inst = agent.new_host_state(CREDENTIAL, proto, state, 0)?;
    Ok(Value::object(inst))
}

fn credentials_create(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let opts = args.first().copied().unwrap_or(Value::UNDEFINED);
    let Some(opts_obj) = opts.as_object() else {
        return rejected_dom_exception(
            agent,
            "NotSupportedError",
            "CredentialCreationOptions must be an object",
        );
    };

    let pk_v = opt_prop(agent, opts_obj, "publicKey")?;
    if let Some(pk_obj) = pk_v.as_object() {
        // Validate challenge
        let challenge_v = opt_prop(agent, pk_obj, "challenge")?;
        let challenge = match extract_buffer_bytes(agent, challenge_v, MAX_WEBAUTHN_BYTES) {
            Ok(b) if !b.is_empty() => b,
            _ => {
                return rejected_type_error(
                    agent,
                    "publicKey.challenge must be a non-empty BufferSource",
                );
            }
        };
        // Validate rp
        let rp_v = opt_prop(agent, pk_obj, "rp")?;
        let Some(rp_obj) = rp_v.as_object() else {
            return rejected_type_error(agent, "publicKey.rp must be an object");
        };
        let rp_id_v = opt_prop(agent, rp_obj, "id")?;
        let rp_name_v = opt_prop(agent, rp_obj, "name")?;
        let rp_id = if !rp_id_v.is_nullish() {
            to_lossy(agent, rp_id_v)?
        } else if !rp_name_v.is_nullish() {
            to_lossy(agent, rp_name_v)?
        } else {
            return rejected_type_error(agent, "publicKey.rp.name is required");
        };
        // Validate user
        let user_v = opt_prop(agent, pk_obj, "user")?;
        let Some(user_obj) = user_v.as_object() else {
            return rejected_type_error(agent, "publicKey.user must be an object");
        };
        let user_id_v = opt_prop(agent, user_obj, "id")?;
        let user_handle = match extract_buffer_bytes(agent, user_id_v, MAX_WEBAUTHN_BYTES) {
            Ok(b) if !b.is_empty() => b,
            _ => {
                return rejected_type_error(
                    agent,
                    "publicKey.user.id must be a non-empty BufferSource",
                );
            }
        };
        // Bounded store check before mutation
        let full = with_page(agent, |_, page| {
            Ok(page.devices.passkeys.borrow().len() >= MAX_PASSKEYS)
        })?;
        if full {
            return rejected_dom_exception(
                agent,
                "QuotaExceededError",
                "virtual passkey store capacity reached",
            );
        }
        let seq = with_page(agent, |_, page| {
            let next = page.devices.next_credential_seq.get().saturating_add(1);
            page.devices.next_credential_seq.set(next);
            Ok(next)
        })?;
        let raw_id =
            simple_hash_bytes(&[rp_id.as_bytes(), &user_handle, &seq.to_le_bytes()])[..16].to_vec();
        let id = encode_base64url(&raw_id);
        let challenge_b64 = encode_base64url(&challenge);
        let client_data_json = format!(
            "{{\"type\":\"webauthn.create\",\"challenge\":\"{challenge_b64}\",\"origin\":\"https://{rp_id}\"}}"
        )
        .into_bytes();
        let attestation_object =
            simple_hash_bytes(&[b"attestation", &raw_id, &client_data_json]).to_vec();

        with_page(agent, |_, page| {
            page.devices.passkeys.borrow_mut().push(PasskeyRecord {
                id: id.clone(),
                raw_id: raw_id.clone(),
                rp_id,
                user_handle: user_handle.clone(),
                sign_count: 0,
            });
            Ok(())
        })?;

        let proto = prototype(agent, PUBLIC_KEY_CREDENTIAL)?;
        let state = CredentialState {
            id,
            cred_type: "public-key".to_owned(),
            password: None,
            provider: None,
            name: String::new(),
            icon_url: String::new(),
            raw_id,
            authenticator_attachment: Some("platform".to_owned()),
            client_data_json,
            attestation_object: Some(attestation_object),
            authenticator_data: None,
            signature: None,
            user_handle: Some(user_handle),
        };
        let inst = Value::object(agent.new_host_state(CREDENTIAL, proto, state, 0)?);
        return agent.promise_resolved_with(inst).map(Value::object);
    }

    let pw_v = opt_prop(agent, opts_obj, "password")?;
    if pw_v.as_object().is_some() {
        let ctor = Value::object(constructor_of(agent, PASSWORD_CREDENTIAL)?);
        let inst = agent.construct(ctor, &[pw_v])?;
        return agent.promise_resolved_with(inst).map(Value::object);
    }

    let fed_v = opt_prop(agent, opts_obj, "federated")?;
    if fed_v.as_object().is_some() {
        let ctor = Value::object(constructor_of(agent, FEDERATED_CREDENTIAL)?);
        let inst = agent.construct(ctor, &[fed_v])?;
        return agent.promise_resolved_with(inst).map(Value::object);
    }

    rejected_dom_exception(
        agent,
        "NotSupportedError",
        "no supported credential type specified in options",
    )
}

fn credentials_get(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let opts = args.first().copied().unwrap_or(Value::UNDEFINED);
    let Some(opts_obj) = opts.as_object() else {
        return agent.promise_resolved_with(Value::NULL).map(Value::object);
    };

    let pk_v = opt_prop(agent, opts_obj, "publicKey")?;
    if let Some(pk_obj) = pk_v.as_object() {
        let challenge_v = opt_prop(agent, pk_obj, "challenge")?;
        let challenge = match extract_buffer_bytes(agent, challenge_v, MAX_WEBAUTHN_BYTES) {
            Ok(b) if !b.is_empty() => b,
            _ => {
                return rejected_type_error(
                    agent,
                    "publicKey.challenge must be a non-empty BufferSource",
                );
            }
        };
        let rp_id_v = opt_prop(agent, pk_obj, "rpId")?;
        let rp_filter = if rp_id_v.is_nullish() {
            None
        } else {
            Some(to_lossy(agent, rp_id_v)?)
        };

        // Optional allowCredentials filter
        let mut allowed_ids: Vec<Vec<u8>> = Vec::new();
        let allow_v = opt_prop(agent, pk_obj, "allowCredentials")?;
        if let Some(allow_obj) = allow_v.as_object() {
            let len_v = opt_prop(agent, allow_obj, "length")?;
            let len = (agent.to_number(len_v).unwrap_or(0.0).max(0.0) as usize).min(MAX_PASSKEYS);
            for idx in 0..len {
                let k = agent.heap.key(&idx.to_string())?;
                let item = agent.get(allow_obj, k)?;
                if let Some(item_obj) = item.as_object() {
                    let id_v = opt_prop(agent, item_obj, "id")?;
                    if let Ok(bytes) = extract_buffer_bytes(agent, id_v, MAX_WEBAUTHN_BYTES) {
                        allowed_ids.push(bytes);
                    }
                }
            }
        }

        let matched = with_page(agent, |_, page| {
            let mut store = page.devices.passkeys.borrow_mut();
            let found = store.iter_mut().find(|rec| {
                let rp_ok = match &rp_filter {
                    Some(rp) => rec.rp_id == *rp,
                    None => true,
                };
                let id_ok = if allowed_ids.is_empty() {
                    true
                } else {
                    allowed_ids.iter().any(|a| a == &rec.raw_id)
                };
                rp_ok && id_ok
            });
            match found {
                Some(rec) => {
                    rec.sign_count = rec.sign_count.saturating_add(1);
                    Ok(Some(rec.clone()))
                }
                None => Ok(None),
            }
        })?;

        let Some(rec) = matched else {
            return rejected_dom_exception(
                agent,
                "NotAllowedError",
                "no matching passkey credential found",
            );
        };

        let challenge_b64 = encode_base64url(&challenge);
        let client_data_json = format!(
            "{{\"type\":\"webauthn.get\",\"challenge\":\"{challenge_b64}\",\"origin\":\"https://{}\"}}",
            rec.rp_id
        )
        .into_bytes();
        let mut auth_data = simple_hash_bytes(&[rec.rp_id.as_bytes()]).to_vec();
        auth_data.push(0x05); // UP | UV flags
        auth_data.extend_from_slice(&rec.sign_count.to_be_bytes());
        let signature =
            simple_hash_bytes(&[b"assertion", &rec.raw_id, &auth_data, &client_data_json]).to_vec();

        let proto = prototype(agent, PUBLIC_KEY_CREDENTIAL)?;
        let state = CredentialState {
            id: rec.id,
            cred_type: "public-key".to_owned(),
            password: None,
            provider: None,
            name: String::new(),
            icon_url: String::new(),
            raw_id: rec.raw_id,
            authenticator_attachment: Some("platform".to_owned()),
            client_data_json,
            attestation_object: None,
            authenticator_data: Some(auth_data),
            signature: Some(signature),
            user_handle: Some(rec.user_handle),
        };
        let inst = Value::object(agent.new_host_state(CREDENTIAL, proto, state, 0)?);
        return agent.promise_resolved_with(inst).map(Value::object);
    }

    // Password / Federated credential lookup
    let mediation_v = opt_prop(agent, opts_obj, "mediation")?;
    let is_silent = if mediation_v.is_nullish() {
        false
    } else {
        to_lossy(agent, mediation_v)? == "silent"
    };
    let prevent_silent = with_page(agent, |_, page| {
        Ok(page.devices.prevent_silent_access.get())
    })?;
    if is_silent && prevent_silent {
        return agent.promise_resolved_with(Value::NULL).map(Value::object);
    }
    let pw_prop = opt_prop(agent, opts_obj, "password")?;
    let want_pw = agent.to_boolean(pw_prop);
    let want_fed = opt_prop(agent, opts_obj, "federated")?
        .as_object()
        .is_some();
    let stored = with_page(agent, |_, page| {
        let list = page.devices.stored_credentials.borrow();
        let found = list.iter().find(|c| match c {
            StoredCredential::Password { .. } => want_pw,
            StoredCredential::Federated { .. } => want_fed,
        });
        Ok(found.cloned())
    })?;
    match stored {
        Some(StoredCredential::Password {
            id,
            password,
            name,
            icon_url,
        }) => {
            let proto = prototype(agent, PASSWORD_CREDENTIAL)?;
            let state = CredentialState {
                id,
                cred_type: "password".to_owned(),
                password: Some(password),
                provider: None,
                name,
                icon_url,
                raw_id: Vec::new(),
                authenticator_attachment: None,
                client_data_json: Vec::new(),
                attestation_object: None,
                authenticator_data: None,
                signature: None,
                user_handle: None,
            };
            let inst = Value::object(agent.new_host_state(CREDENTIAL, proto, state, 0)?);
            agent.promise_resolved_with(inst).map(Value::object)
        }
        Some(StoredCredential::Federated {
            id,
            provider,
            name,
            icon_url,
        }) => {
            let proto = prototype(agent, FEDERATED_CREDENTIAL)?;
            let state = CredentialState {
                id,
                cred_type: "federated".to_owned(),
                password: None,
                provider: Some(provider),
                name,
                icon_url,
                raw_id: Vec::new(),
                authenticator_attachment: None,
                client_data_json: Vec::new(),
                attestation_object: None,
                authenticator_data: None,
                signature: None,
                user_handle: None,
            };
            let inst = Value::object(agent.new_host_state(CREDENTIAL, proto, state, 0)?);
            agent.promise_resolved_with(inst).map(Value::object)
        }
        None => agent.promise_resolved_with(Value::NULL).map(Value::object),
    }
}

fn credentials_store(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let cred = args.first().copied().unwrap_or(Value::UNDEFINED);
    let Ok(s) = cred_state(agent, cred) else {
        return rejected_type_error(agent, "credential must be a Credential instance");
    };
    let entry = if let Some(ref password) = s.password {
        StoredCredential::Password {
            id: s.id.clone(),
            password: password.clone(),
            name: s.name.clone(),
            icon_url: s.icon_url.clone(),
        }
    } else if let Some(ref provider) = s.provider {
        StoredCredential::Federated {
            id: s.id.clone(),
            provider: provider.clone(),
            name: s.name.clone(),
            icon_url: s.icon_url.clone(),
        }
    } else {
        return rejected_dom_exception(
            agent,
            "NotSupportedError",
            "only PasswordCredential and FederatedCredential can be stored",
        );
    };
    let full = with_page(agent, |_, page| {
        let mut store = page.devices.stored_credentials.borrow_mut();
        if store.len() >= MAX_STORED_CREDENTIALS {
            return Ok(true);
        }
        store.push(entry);
        page.devices.prevent_silent_access.set(false);
        Ok(false)
    })?;
    if full {
        return rejected_dom_exception(
            agent,
            "QuotaExceededError",
            "credential store capacity reached",
        );
    }
    agent
        .promise_resolved_with(Value::UNDEFINED)
        .map(Value::object)
}

fn credentials_prevent_silent(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |_, page| {
        page.devices.prevent_silent_access.set(true);
        Ok(())
    })?;
    agent
        .promise_resolved_with(Value::UNDEFINED)
        .map(Value::object)
}

// ===========================================================================
// 2. Payments (`devices.payments`)
// ===========================================================================

#[derive(Clone, Copy, Eq, PartialEq)]
enum PaymentState {
    Created,
    Interactive,
    Closed,
}

struct PaymentRequestState {
    id: String,
    methods: Vec<String>,
    state: Cell<PaymentState>,
}

struct PaymentResponseState {
    request_id: String,
    method_name: String,
    completed: Cell<bool>,
}

fn install_payments(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        PAYMENT_REQUEST,
        Some(events::TARGET),
        construct_payment_request,
        2,
        &[
            ("id", "get id", payment_req_id),
            ("shippingAddress", "get shippingAddress", return_null),
            ("shippingOption", "get shippingOption", return_null),
            ("shippingType", "get shippingType", return_null),
        ],
        |agent, proto| {
            define_method(agent, proto, "canMakePayment", payment_req_can_make, 0)?;
            define_method(agent, proto, "show", payment_req_show, 0)?;
            define_method(agent, proto, "abort", payment_req_abort, 0)
        },
    )?;

    install_interface(
        agent,
        PAYMENT_RESPONSE,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[
            ("requestId", "get requestId", payment_resp_request_id),
            ("methodName", "get methodName", payment_resp_method_name),
            ("details", "get details", payment_resp_details),
            ("shippingAddress", "get shippingAddress", return_null),
            ("shippingOption", "get shippingOption", return_null),
            ("payerName", "get payerName", return_null),
            ("payerEmail", "get payerEmail", return_null),
            ("payerPhone", "get payerPhone", return_null),
        ],
        |agent, proto| define_method(agent, proto, "complete", payment_resp_complete, 0),
    )
}

fn return_null(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::NULL)
}

fn validate_iso_currency(currency: &str) -> bool {
    currency.len() == 3 && currency.bytes().all(|b| b.is_ascii_alphabetic())
}

fn validate_decimal_amount(value: &str, allow_negative: bool) -> bool {
    if value.is_empty() || value.len() > 64 {
        return false;
    }
    let rest = if let Some(stripped) = value.strip_prefix('-') {
        if !allow_negative {
            return false;
        }
        stripped
    } else {
        value
    };
    if rest.is_empty() {
        return false;
    }
    let mut parts = rest.split('.');
    let int_part = parts.next().unwrap_or("");
    if int_part.is_empty() || !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if let Some(frac) = parts.next() {
        if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    parts.next().is_none()
}

fn validate_payment_item(agent: &mut Agent, item_val: Value, allow_negative: bool) -> JsResult<()> {
    let Some(item_obj) = item_val.as_object() else {
        return agent.type_error("PaymentItem must be an object");
    };
    let amount_v = opt_prop(agent, item_obj, "amount")?;
    let Some(amount_obj) = amount_v.as_object() else {
        return agent.type_error("PaymentItem.amount must be an object");
    };
    let cur_v = opt_prop(agent, amount_obj, "currency")?;
    let val_v = opt_prop(agent, amount_obj, "value")?;
    if cur_v.is_nullish() || val_v.is_nullish() {
        return agent.type_error("PaymentCurrencyAmount requires currency and value");
    }
    let currency = to_lossy(agent, cur_v)?;
    if !validate_iso_currency(&currency) {
        return range_error(agent, "invalid ISO 4217 currency code");
    }
    let value = to_lossy(agent, val_v)?;
    if !validate_decimal_amount(&value, allow_negative) {
        return agent.type_error("invalid or negative payment amount value");
    }
    Ok(())
}

fn construct_payment_request(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("PaymentRequest requires new");
    };
    let method_data_v = required_arg(agent, args, 0)?;
    let details_v = required_arg(agent, args, 1)?;

    // Validate methodData sequence
    let Some(md_obj) = method_data_v.as_object() else {
        return agent.type_error("methodData must be a sequence");
    };
    let md_len_v = opt_prop(agent, md_obj, "length")?;
    let md_len = agent.to_number(md_len_v)?;
    if !md_len.is_finite() || md_len < 1.0 {
        return agent.type_error("methodData must contain at least one payment method");
    }
    let md_count = (md_len as usize).min(MAX_PAYMENT_METHODS.saturating_add(1));
    if md_count > MAX_PAYMENT_METHODS {
        return range_error(agent, "too many payment methods");
    }
    let mut methods = Vec::with_capacity(md_count);
    for idx in 0..md_count {
        let k = agent.heap.key(&idx.to_string())?;
        let entry = agent.get(md_obj, k)?;
        let Some(entry_obj) = entry.as_object() else {
            return agent.type_error("PaymentMethodData entry must be an object");
        };
        let sm_v = opt_prop(agent, entry_obj, "supportedMethods")?;
        if sm_v.is_nullish() {
            return agent.type_error("PaymentMethodData.supportedMethods is required");
        }
        let sm = to_lossy(agent, sm_v)?;
        if sm.is_empty() {
            return agent.type_error("PaymentMethodData.supportedMethods must not be empty");
        }
        methods.push(sm);
    }

    // Validate details
    let Some(details_obj) = details_v.as_object() else {
        return agent.type_error("details must be an object");
    };
    let total_v = opt_prop(agent, details_obj, "total")?;
    validate_payment_item(agent, total_v, false)?;

    // Validate optional displayItems
    let items_v = opt_prop(agent, details_obj, "displayItems")?;
    if let Some(items_obj) = items_v.as_object() {
        let len_v = opt_prop(agent, items_obj, "length")?;
        let len = agent.to_number(len_v)?;
        if len.is_finite() && len > 0.0 {
            let count = (len as usize).min(MAX_PAYMENT_DISPLAY_ITEMS.saturating_add(1));
            if count > MAX_PAYMENT_DISPLAY_ITEMS {
                return range_error(agent, "too many displayItems");
            }
            for idx in 0..count {
                let k = agent.heap.key(&idx.to_string())?;
                let item = agent.get(items_obj, k)?;
                validate_payment_item(agent, item, true)?;
            }
        }
    }

    let id_v = opt_prop(agent, details_obj, "id")?;
    let id = if !id_v.is_nullish() {
        to_lossy(agent, id_v)?
    } else {
        let seq = with_page(agent, |_, page| {
            let next = page.devices.next_payment_seq.get().saturating_add(1);
            page.devices.next_payment_seq.set(next);
            Ok(next)
        })?;
        format!("rustic-pay-{seq}")
    };

    let proto = agent.host_prototype_from_new_target(PAYMENT_REQUEST, new_target)?;
    let state = PaymentRequestState {
        id,
        methods,
        state: Cell::new(PaymentState::Created),
    };
    let inst = Value::object(agent.new_host_state(PAYMENT_REQUEST, proto, state, 0)?);
    events::register_target(agent, inst)?;
    Ok(inst)
}

fn payment_req_state(agent: &mut Agent, this: Value) -> JsResult<Rc<PaymentRequestState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a PaymentRequest receiver");
    };
    match agent.host_state::<PaymentRequestState>(obj, PAYMENT_REQUEST) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a PaymentRequest receiver"),
    }
}

fn payment_req_id(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = payment_req_state(agent, this)?;
    agent.string(&s.id)
}

fn payment_req_can_make(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = payment_req_state(agent, this)?;
    let ok = s.state.get() == PaymentState::Created && !s.methods.is_empty();
    agent
        .promise_resolved_with(Value::boolean(ok))
        .map(Value::object)
}

fn payment_req_show(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = payment_req_state(agent, this)?;
    if s.state.get() != PaymentState::Created {
        return rejected_dom_exception(
            agent,
            "InvalidStateError",
            "PaymentRequest is not in created state",
        );
    }
    if !activation::has_transient(agent) {
        return rejected_dom_exception(
            agent,
            "SecurityError",
            "PaymentRequest.show() requires transient user activation",
        );
    }
    let _ = activation::consume(agent);
    s.state.set(PaymentState::Interactive);

    let proto = prototype(agent, PAYMENT_RESPONSE)?;
    let resp_state = PaymentResponseState {
        request_id: s.id.clone(),
        method_name: s.methods.first().cloned().unwrap_or_default(),
        completed: Cell::new(false),
    };
    let resp = Value::object(agent.new_host_state(PAYMENT_RESPONSE, proto, resp_state, 0)?);
    events::register_target(agent, resp)?;
    agent.promise_resolved_with(resp).map(Value::object)
}

fn payment_req_abort(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = payment_req_state(agent, this)?;
    if s.state.get() == PaymentState::Closed {
        return rejected_dom_exception(
            agent,
            "InvalidStateError",
            "PaymentRequest is already closed",
        );
    }
    s.state.set(PaymentState::Closed);
    agent
        .promise_resolved_with(Value::UNDEFINED)
        .map(Value::object)
}

fn payment_resp_state(agent: &mut Agent, this: Value) -> JsResult<Rc<PaymentResponseState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a PaymentResponse receiver");
    };
    match agent.host_state::<PaymentResponseState>(obj, PAYMENT_RESPONSE) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a PaymentResponse receiver"),
    }
}

fn payment_resp_request_id(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = payment_resp_state(agent, this)?;
    agent.string(&s.request_id)
}

fn payment_resp_method_name(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = payment_resp_state(agent, this)?;
    agent.string(&s.method_name)
}

fn payment_resp_details(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = payment_resp_state(agent, this)?;
    Ok(Value::object(agent.new_object()?))
}

fn payment_resp_complete(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let s = payment_resp_state(agent, this)?;
    if s.completed.get() {
        return rejected_dom_exception(
            agent,
            "InvalidStateError",
            "PaymentResponse.complete() has already been called",
        );
    }
    let result_v = args.first().copied().unwrap_or(Value::UNDEFINED);
    if result_v != Value::UNDEFINED {
        let r = to_lossy(agent, result_v)?;
        if !matches!(r.as_str(), "" | "success" | "fail" | "unknown") {
            return rejected_type_error(agent, "invalid PaymentComplete value");
        }
    }
    s.completed.set(true);
    agent
        .promise_resolved_with(Value::UNDEFINED)
        .map(Value::object)
}

// ===========================================================================
// 3. Notifications, Push & Badging (`devices.notifications`)
// ===========================================================================

struct NotificationState {
    id: u64,
    title: String,
    body: String,
    tag: String,
    dir: String,
    lang: String,
    icon: String,
    silent: bool,
    closed: Cell<bool>,
}

struct PushSubscriptionState {
    endpoint: String,
    p256dh: String,
    auth: String,
    unsubscribed: Cell<bool>,
}

fn install_notifications_and_push(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        NOTIFICATION,
        Some(events::TARGET),
        construct_notification,
        1,
        &[
            ("title", "get title", notif_title),
            ("body", "get body", notif_body),
            ("tag", "get tag", notif_tag),
            ("dir", "get dir", notif_dir),
            ("lang", "get lang", notif_lang),
            ("icon", "get icon", notif_icon),
            ("silent", "get silent", notif_silent),
            ("data", "get data", return_null),
        ],
        |agent, proto| define_method(agent, proto, "close", notif_close, 0),
    )?;

    let notif_ctor = constructor_of(agent, NOTIFICATION)?;
    define_getter(agent, notif_ctor, "permission", notif_static_permission)?;
    define_method(
        agent,
        notif_ctor,
        "requestPermission",
        notif_request_permission,
        0,
    )?;

    install_interface(
        agent,
        PUSH_SUBSCRIPTION,
        None,
        illegal_constructor,
        0,
        &[
            ("endpoint", "get endpoint", push_sub_endpoint),
            ("expirationTime", "get expirationTime", return_null),
        ],
        |agent, proto| {
            define_method(agent, proto, "toJSON", push_sub_to_json, 0)?;
            define_method(agent, proto, "unsubscribe", push_sub_unsubscribe, 0)
        },
    )?;

    install_interface(
        agent,
        PUSH_MANAGER,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "subscribe", push_mgr_subscribe, 0)?;
            define_method(agent, proto, "getSubscription", push_mgr_get_sub, 0)?;
            define_method(agent, proto, "permissionState", push_mgr_perm_state, 0)
        },
    )?;

    // Wire `ServiceWorkerRegistration.prototype.pushManager` if installed.
    if let Some(swr_proto) = agent.host_interface_prototype("ServiceWorkerRegistration") {
        define_getter(agent, swr_proto, "pushManager", swr_push_manager_getter)?;
    }

    // Wire Badging API onto `Navigator.prototype`.
    if let Some(nav_proto) = agent.host_interface_prototype("Navigator") {
        define_method(agent, nav_proto, "setAppBadge", navigator_set_app_badge, 0)?;
        define_method(
            agent,
            nav_proto,
            "clearAppBadge",
            navigator_clear_app_badge,
            0,
        )?;
    }
    Ok(())
}

fn notif_static_permission(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let perm = with_page(agent, |_, page| {
        Ok(page.devices.notification_permission.get())
    })?;
    agent.string(perm.as_notification_str())
}

fn notif_request_permission(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let perm = with_page(agent, |_, page| {
        Ok(page.devices.notification_permission.get())
    })?;
    let val = agent.string(perm.as_notification_str())?;
    if let Some(&cb) = args.first() {
        if agent.is_callable(cb) {
            let _ = agent.call(cb, Value::UNDEFINED, &[val])?;
        }
    }
    agent.promise_resolved_with(val).map(Value::object)
}

fn construct_notification(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("Notification requires new");
    };
    let title_v = required_arg(agent, args, 0)?;
    let title = to_lossy(agent, title_v)?;
    if title.len() > MAX_NOTIFICATION_TEXT {
        return range_error(agent, "Notification title exceeds maximum length");
    }
    let mut body = String::new();
    let mut tag = String::new();
    let mut dir = "auto".to_owned();
    let mut lang = String::new();
    let mut icon = String::new();
    let mut silent = false;
    if let Some(&opts_v) = args.get(1) {
        if !opts_v.is_nullish() {
            let Some(opts_obj) = opts_v.as_object() else {
                return agent.type_error("NotificationOptions must be an object");
            };
            let v = opt_prop(agent, opts_obj, "body")?;
            if v != Value::UNDEFINED {
                body = to_lossy(agent, v)?;
                if body.len() > MAX_NOTIFICATION_TEXT {
                    return range_error(agent, "Notification body exceeds maximum length");
                }
            }
            let v = opt_prop(agent, opts_obj, "tag")?;
            if v != Value::UNDEFINED {
                tag = to_lossy(agent, v)?;
            }
            let v = opt_prop(agent, opts_obj, "dir")?;
            if v != Value::UNDEFINED {
                let d = to_lossy(agent, v)?;
                if !matches!(d.as_str(), "auto" | "ltr" | "rtl") {
                    return agent.type_error("invalid NotificationDirection");
                }
                dir = d;
            }
            let v = opt_prop(agent, opts_obj, "lang")?;
            if v != Value::UNDEFINED {
                lang = to_lossy(agent, v)?;
            }
            let v = opt_prop(agent, opts_obj, "icon")?;
            if v != Value::UNDEFINED {
                icon = to_lossy(agent, v)?;
            }
            let v = opt_prop(agent, opts_obj, "silent")?;
            if v != Value::UNDEFINED {
                silent = agent.to_boolean(v);
            }
        }
    }

    let id = with_page(agent, |_, page| {
        let mut active = page.devices.notifications.borrow_mut();
        if !tag.is_empty() {
            active.retain(|n| n.tag != tag);
        }
        if active.len() >= MAX_NOTIFICATIONS {
            active.remove(0);
        }
        let next = page.devices.next_notification_id.get().saturating_add(1);
        page.devices.next_notification_id.set(next);
        active.push(ActiveNotification {
            id: next,
            tag: tag.clone(),
        });
        Ok(next)
    })?;

    let proto = agent.host_prototype_from_new_target(NOTIFICATION, new_target)?;
    let state = NotificationState {
        id,
        title,
        body,
        tag,
        dir,
        lang,
        icon,
        silent,
        closed: Cell::new(false),
    };
    let inst = Value::object(agent.new_host_state(NOTIFICATION, proto, state, 0)?);
    events::register_target(agent, inst)?;
    Ok(inst)
}

fn notif_state(agent: &mut Agent, this: Value) -> JsResult<Rc<NotificationState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a Notification receiver");
    };
    match agent.host_state::<NotificationState>(obj, NOTIFICATION) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a Notification receiver"),
    }
}

fn notif_title(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = notif_state(agent, this)?;
    agent.string(&s.title)
}

fn notif_body(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = notif_state(agent, this)?;
    agent.string(&s.body)
}

fn notif_tag(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = notif_state(agent, this)?;
    agent.string(&s.tag)
}

fn notif_dir(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = notif_state(agent, this)?;
    agent.string(&s.dir)
}

fn notif_lang(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = notif_state(agent, this)?;
    agent.string(&s.lang)
}

fn notif_icon(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = notif_state(agent, this)?;
    agent.string(&s.icon)
}

fn notif_silent(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = notif_state(agent, this)?;
    Ok(Value::boolean(s.silent))
}

fn notif_close(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = notif_state(agent, this)?;
    if !s.closed.get() {
        s.closed.set(true);
        let id = s.id;
        with_page(agent, |_, page| {
            page.devices
                .notifications
                .borrow_mut()
                .retain(|n| n.id != id);
            Ok(())
        })?;
    }
    Ok(Value::UNDEFINED)
}

fn swr_push_manager_getter(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    if let Some(existing) = with_page(agent, |_, page| {
        Ok(page.devices.push_manager_obj.borrow().map(|(v, _)| v))
    })? {
        return Ok(existing);
    }
    let proto = prototype(agent, PUSH_MANAGER)?;
    let obj = Value::object(agent.new_object_with(Some(proto))?);
    let root = agent.root(obj)?;
    with_page(agent, |_, page| {
        *page.devices.push_manager_obj.borrow_mut() = Some((obj, root));
        Ok(())
    })?;
    Ok(obj)
}

fn push_mgr_perm_state(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let perm = with_page(agent, |_, page| {
        Ok(page.devices.notification_permission.get())
    })?;
    let val = agent.string(perm.as_push_str())?;
    agent.promise_resolved_with(val).map(Value::object)
}

fn push_mgr_subscribe(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let perm = with_page(agent, |_, page| {
        Ok(page.devices.notification_permission.get())
    })?;
    if perm != NotificationPermission::Granted {
        return rejected_dom_exception(
            agent,
            "NotAllowedError",
            "PushManager.subscribe() requires granted notification permission",
        );
    }
    let rec = with_page(agent, |_, page| {
        let seq = page.devices.next_push_seq.get().saturating_add(1);
        if seq > MAX_PUSH_SUBSCRIPTIONS as u64 {
            return Ok(None);
        }
        page.devices.next_push_seq.set(seq);
        let endpoint = format!("https://push.rustic.invalid/sub/{seq}");
        let p256dh = encode_base64url(&simple_hash_bytes(&[b"p256dh", &seq.to_le_bytes()]));
        let auth = encode_base64url(&simple_hash_bytes(&[b"auth", &seq.to_le_bytes()])[..16]);
        let rec = PushSubRecord {
            endpoint,
            p256dh,
            auth,
        };
        *page.devices.push_subscription.borrow_mut() = Some(rec.clone());
        Ok(Some(rec))
    })?;
    let Some(rec) = rec else {
        return rejected_dom_exception(
            agent,
            "QuotaExceededError",
            "push subscription limit reached",
        );
    };
    let sub = make_push_subscription(agent, rec)?;
    agent.promise_resolved_with(sub).map(Value::object)
}

fn push_mgr_get_sub(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let rec = with_page(agent, |_, page| {
        Ok(page.devices.push_subscription.borrow().clone())
    })?;
    match rec {
        Some(r) => {
            let sub = make_push_subscription(agent, r)?;
            agent.promise_resolved_with(sub).map(Value::object)
        }
        None => agent.promise_resolved_with(Value::NULL).map(Value::object),
    }
}

fn make_push_subscription(agent: &mut Agent, rec: PushSubRecord) -> JsResult<Value> {
    let proto = prototype(agent, PUSH_SUBSCRIPTION)?;
    let state = PushSubscriptionState {
        endpoint: rec.endpoint,
        p256dh: rec.p256dh,
        auth: rec.auth,
        unsubscribed: Cell::new(false),
    };
    Ok(Value::object(agent.new_host_state(
        PUSH_SUBSCRIPTION,
        proto,
        state,
        0,
    )?))
}

fn push_sub_state(agent: &mut Agent, this: Value) -> JsResult<Rc<PushSubscriptionState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a PushSubscription receiver");
    };
    match agent.host_state::<PushSubscriptionState>(obj, PUSH_SUBSCRIPTION) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a PushSubscription receiver"),
    }
}

fn push_sub_endpoint(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = push_sub_state(agent, this)?;
    agent.string(&s.endpoint)
}

fn push_sub_to_json(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = push_sub_state(agent, this)?;
    let obj = agent.new_object()?;
    let ep = agent.string(&s.endpoint)?;
    set_data_prop(agent, obj, "endpoint", ep)?;
    set_data_prop(agent, obj, "expirationTime", Value::NULL)?;
    let keys = agent.new_object()?;
    let p256dh = agent.string(&s.p256dh)?;
    let auth = agent.string(&s.auth)?;
    set_data_prop(agent, keys, "p256dh", p256dh)?;
    set_data_prop(agent, keys, "auth", auth)?;
    set_data_prop(agent, obj, "keys", Value::object(keys))?;
    Ok(Value::object(obj))
}

fn push_sub_unsubscribe(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = push_sub_state(agent, this)?;
    if s.unsubscribed.get() {
        return agent.promise_resolved_with(Value::FALSE).map(Value::object);
    }
    s.unsubscribed.set(true);
    with_page(agent, |_, page| {
        *page.devices.push_subscription.borrow_mut() = None;
        Ok(())
    })?;
    agent.promise_resolved_with(Value::TRUE).map(Value::object)
}

fn navigator_set_app_badge(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    let contents = args.first().copied().unwrap_or(Value::UNDEFINED);
    let badge = if contents == Value::UNDEFINED {
        AppBadgeState::Flag
    } else {
        let n = agent.to_number(contents)?;
        if !n.is_finite() || n < 0.0 || n > 9_007_199_254_740_991.0 {
            return rejected_type_error(
                agent,
                "setAppBadge contents must be a non-negative finite integer",
            );
        }
        let count = n.trunc() as u64;
        if count == 0 {
            AppBadgeState::None
        } else {
            AppBadgeState::Count(count)
        }
    };
    with_page(agent, |_, page| {
        page.devices.app_badge.set(badge);
        Ok(())
    })?;
    agent
        .promise_resolved_with(Value::UNDEFINED)
        .map(Value::object)
}

fn navigator_clear_app_badge(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    with_page(agent, |_, page| {
        page.devices.app_badge.set(AppBadgeState::None);
        Ok(())
    })?;
    agent
        .promise_resolved_with(Value::UNDEFINED)
        .map(Value::object)
}

// ===========================================================================
// 4. Geolocation & Sensors (`devices.sensors`)
// ===========================================================================

struct GeoPosState {
    pos: MockGeolocationPosition,
}

struct GeoErrState {
    code: u16,
    message: String,
}

struct DeviceOrientationExtra {
    alpha: Option<f64>,
    beta: Option<f64>,
    gamma: Option<f64>,
    absolute: bool,
}

struct DeviceMotionExtra {
    accel: Option<[Option<f64>; 3]>,
    accel_gravity: Option<[Option<f64>; 3]>,
    rotation: Option<[Option<f64>; 3]>,
    interval: f64,
}

struct SensorState {
    _kind: &'static str,
    _frequency_hz: f64,
    activated: Cell<bool>,
    has_reading: Cell<bool>,
    timestamp: Cell<Option<f64>>,
    reading: Cell<[f64; 3]>,
}

fn install_geolocation_and_sensors(agent: &mut Agent) -> JsResult<()> {
    // Geolocation
    install_interface(
        agent,
        GEOLOCATION_COORDINATES,
        None,
        illegal_constructor,
        0,
        &[
            ("latitude", "get latitude", geo_coords_lat),
            ("longitude", "get longitude", geo_coords_lon),
            ("altitude", "get altitude", geo_coords_alt),
            ("accuracy", "get accuracy", geo_coords_acc),
            (
                "altitudeAccuracy",
                "get altitudeAccuracy",
                geo_coords_alt_acc,
            ),
            ("heading", "get heading", geo_coords_heading),
            ("speed", "get speed", geo_coords_speed),
        ],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        GEOLOCATION_POSITION,
        None,
        illegal_constructor,
        0,
        &[
            ("coords", "get coords", geo_pos_coords),
            ("timestamp", "get timestamp", geo_pos_timestamp),
        ],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        GEOLOCATION_POSITION_ERROR,
        None,
        illegal_constructor,
        0,
        &[
            ("code", "get code", geo_err_code),
            ("message", "get message", geo_err_message),
        ],
        |agent, proto| {
            define_const_number(agent, proto, "PERMISSION_DENIED", 1.0)?;
            define_const_number(agent, proto, "POSITION_UNAVAILABLE", 2.0)?;
            define_const_number(agent, proto, "TIMEOUT", 3.0)
        },
    )?;
    let geo_err_ctor = constructor_of(agent, GEOLOCATION_POSITION_ERROR)?;
    define_const_number(agent, geo_err_ctor, "PERMISSION_DENIED", 1.0)?;
    define_const_number(agent, geo_err_ctor, "POSITION_UNAVAILABLE", 2.0)?;
    define_const_number(agent, geo_err_ctor, "TIMEOUT", 3.0)?;

    install_interface(
        agent,
        GEOLOCATION,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "getCurrentPosition", geo_get_current, 1)?;
            define_method(agent, proto, "watchPosition", geo_watch_position, 1)?;
            define_method(agent, proto, "clearWatch", geo_clear_watch, 1)
        },
    )?;

    if let Some(nav_proto) = agent.host_interface_prototype("Navigator") {
        define_getter(
            agent,
            nav_proto,
            "geolocation",
            navigator_geolocation_getter,
        )?;
    }

    // DeviceOrientationEvent & DeviceMotionEvent
    install_interface(
        agent,
        DEVICE_ORIENTATION_EVENT,
        Some("Event"),
        construct_device_orientation_event,
        1,
        &[
            ("alpha", "get alpha", dev_orient_alpha),
            ("beta", "get beta", dev_orient_beta),
            ("gamma", "get gamma", dev_orient_gamma),
            ("absolute", "get absolute", dev_orient_absolute),
        ],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        DEVICE_MOTION_EVENT,
        Some("Event"),
        construct_device_motion_event,
        1,
        &[
            ("acceleration", "get acceleration", dev_motion_accel),
            (
                "accelerationIncludingGravity",
                "get accelerationIncludingGravity",
                dev_motion_accel_gravity,
            ),
            ("rotationRate", "get rotationRate", dev_motion_rotation),
            ("interval", "get interval", dev_motion_interval),
        ],
        |_, _| Ok(()),
    )?;

    // Generic Sensor API
    install_interface(
        agent,
        SENSOR,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[
            ("activated", "get activated", sensor_activated),
            ("hasReading", "get hasReading", sensor_has_reading),
            ("timestamp", "get timestamp", sensor_timestamp),
        ],
        |agent, proto| {
            define_method(agent, proto, "start", sensor_start, 0)?;
            define_method(agent, proto, "stop", sensor_stop, 0)
        },
    )?;

    for (name, ctor) in [
        (ACCELEROMETER, construct_sensor::<0> as NativeFn),
        (GYROSCOPE, construct_sensor::<1>),
        (MAGNETOMETER, construct_sensor::<2>),
        (LINEAR_ACCELERATION_SENSOR, construct_sensor::<3>),
        (GRAVITY_SENSOR, construct_sensor::<4>),
    ] {
        install_interface(
            agent,
            name,
            Some(SENSOR),
            ctor,
            0,
            &[
                ("x", "get x", sensor_axis::<0>),
                ("y", "get y", sensor_axis::<1>),
                ("z", "get z", sensor_axis::<2>),
            ],
            |_, _| Ok(()),
        )?;
    }

    Ok(())
}

fn navigator_geolocation_getter(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    if let Some(existing) = with_page(agent, |_, page| {
        Ok(page.devices.geolocation_obj.borrow().map(|(v, _)| v))
    })? {
        return Ok(existing);
    }
    let proto = prototype(agent, GEOLOCATION)?;
    let obj = Value::object(agent.new_object_with(Some(proto))?);
    let root = agent.root(obj)?;
    with_page(agent, |_, page| {
        *page.devices.geolocation_obj.borrow_mut() = Some((obj, root));
        Ok(())
    })?;
    Ok(obj)
}

fn deliver_geolocation(
    agent: &mut Agent,
    success_cb: Value,
    error_cb: Option<Value>,
) -> JsResult<()> {
    let (granted, mock_pos) = with_page(agent, |_, page| {
        Ok((
            page.devices.geolocation_permission.get(),
            *page.devices.mock_geolocation.borrow(),
        ))
    })?;
    if !granted {
        if let Some(err_cb) = error_cb {
            if agent.is_callable(err_cb) {
                let err = make_geo_error(agent, 1, "User denied Geolocation")?;
                let _ = agent.call(err_cb, Value::UNDEFINED, &[err])?;
            }
        }
        return Ok(());
    }
    match mock_pos {
        Some(pos) => {
            let pos_val = make_geo_position(agent, pos)?;
            let _ = agent.call(success_cb, Value::UNDEFINED, &[pos_val])?;
        }
        None => {
            if let Some(err_cb) = error_cb {
                if agent.is_callable(err_cb) {
                    let err = make_geo_error(agent, 2, "Geolocation position unavailable")?;
                    let _ = agent.call(err_cb, Value::UNDEFINED, &[err])?;
                }
            }
        }
    }
    Ok(())
}

fn make_geo_position(agent: &mut Agent, pos: MockGeolocationPosition) -> JsResult<Value> {
    let proto = prototype(agent, GEOLOCATION_POSITION)?;
    Ok(Value::object(agent.new_host_state(
        GEOLOCATION_POSITION,
        proto,
        GeoPosState { pos },
        0,
    )?))
}

fn make_geo_error(agent: &mut Agent, code: u16, message: &str) -> JsResult<Value> {
    let proto = prototype(agent, GEOLOCATION_POSITION_ERROR)?;
    Ok(Value::object(agent.new_host_state(
        GEOLOCATION_POSITION_ERROR,
        proto,
        GeoErrState {
            code,
            message: message.to_owned(),
        },
        0,
    )?))
}

fn geo_get_current(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let success = required_arg(agent, args, 0)?;
    if !agent.is_callable(success) {
        return agent.type_error("successCallback must be callable");
    }
    let error = args.get(1).copied().filter(|v| !v.is_nullish());
    deliver_geolocation(agent, success, error)?;
    Ok(Value::UNDEFINED)
}

fn geo_watch_position(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let success = required_arg(agent, args, 0)?;
    if !agent.is_callable(success) {
        return agent.type_error("successCallback must be callable");
    }
    let error = args.get(1).copied().filter(|v| !v.is_nullish());
    let watch_id = with_page(agent, |_, page| {
        let mut watches = page.devices.geo_watches.borrow_mut();
        if watches.len() >= MAX_GEO_WATCHES {
            return Ok(None);
        }
        let next = page.devices.next_geo_watch_id.get().saturating_add(1);
        page.devices.next_geo_watch_id.set(next);
        watches.push(next);
        Ok(Some(next))
    })?;
    let Some(id) = watch_id else {
        return throw_dom_exception(
            agent,
            "QuotaExceededError",
            "maximum geolocation watches reached",
        );
    };
    deliver_geolocation(agent, success, error)?;
    Ok(Value::number(f64::from(id)))
}

fn geo_clear_watch(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let id_v = args.first().copied().unwrap_or(Value::UNDEFINED);
    let n = agent.to_number(id_v)?;
    if n.is_finite() && n >= 1.0 && n <= f64::from(u32::MAX) {
        let id = n.trunc() as u32;
        with_page(agent, |_, page| {
            page.devices.geo_watches.borrow_mut().retain(|&w| w != id);
            Ok(())
        })?;
    }
    Ok(Value::UNDEFINED)
}

fn geo_pos_state(agent: &mut Agent, this: Value) -> JsResult<Rc<GeoPosState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a GeolocationPosition receiver");
    };
    match agent.host_state::<GeoPosState>(obj, GEOLOCATION_POSITION) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a GeolocationPosition receiver"),
    }
}

fn geo_coords_state(agent: &mut Agent, this: Value) -> JsResult<Rc<GeoPosState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a GeolocationCoordinates receiver");
    };
    match agent.host_state::<GeoPosState>(obj, GEOLOCATION_COORDINATES) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a GeolocationCoordinates receiver"),
    }
}

fn geo_pos_coords(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = geo_pos_state(agent, this)?;
    let proto = prototype(agent, GEOLOCATION_COORDINATES)?;
    Ok(Value::object(agent.new_host_state(
        GEOLOCATION_COORDINATES,
        proto,
        GeoPosState { pos: s.pos },
        0,
    )?))
}

fn geo_pos_timestamp(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = geo_pos_state(agent, this)?;
    Ok(Value::number(s.pos.timestamp))
}

fn opt_num_to_val(v: Option<f64>) -> Value {
    match v {
        Some(n) => Value::number(n),
        None => Value::NULL,
    }
}

fn geo_coords_lat(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(geo_coords_state(agent, this)?.pos.latitude))
}
fn geo_coords_lon(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(geo_coords_state(agent, this)?.pos.longitude))
}
fn geo_coords_alt(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(opt_num_to_val(geo_coords_state(agent, this)?.pos.altitude))
}
fn geo_coords_acc(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(geo_coords_state(agent, this)?.pos.accuracy))
}
fn geo_coords_alt_acc(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(opt_num_to_val(
        geo_coords_state(agent, this)?.pos.altitude_accuracy,
    ))
}
fn geo_coords_heading(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(opt_num_to_val(geo_coords_state(agent, this)?.pos.heading))
}
fn geo_coords_speed(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(opt_num_to_val(geo_coords_state(agent, this)?.pos.speed))
}

fn geo_err_state(agent: &mut Agent, this: Value) -> JsResult<Rc<GeoErrState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a GeolocationPositionError receiver");
    };
    match agent.host_state::<GeoErrState>(obj, GEOLOCATION_POSITION_ERROR) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a GeolocationPositionError receiver"),
    }
}

fn geo_err_code(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(geo_err_state(agent, this)?.code)))
}

fn geo_err_message(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = geo_err_state(agent, this)?;
    agent.string(&s.message)
}

fn read_opt_f64(agent: &mut Agent, obj: ObjectId, key: &str) -> JsResult<Option<f64>> {
    let v = opt_prop(agent, obj, key)?;
    if v.is_nullish() {
        Ok(None)
    } else {
        Ok(Some(agent.to_number(v)?))
    }
}

fn construct_device_orientation_event(
    agent: &mut Agent,
    _: Value,
    args: &[Value],
) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("DeviceOrientationEvent requires new");
    };
    let arg0 = required_arg(agent, args, 0)?;
    let event_type = Value::string(coerce_string(agent, arg0)?);
    let init = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let flags = events::init_options(agent, init)?;
    let mut extra = DeviceOrientationExtra {
        alpha: None,
        beta: None,
        gamma: None,
        absolute: false,
    };
    if let Some(obj) = init.as_object() {
        extra.alpha = read_opt_f64(agent, obj, "alpha")?;
        extra.beta = read_opt_f64(agent, obj, "beta")?;
        extra.gamma = read_opt_f64(agent, obj, "gamma")?;
        let abs = opt_prop(agent, obj, "absolute")?;
        extra.absolute = agent.to_boolean(abs);
    }
    let extra_obj = agent.new_host_state(
        DEVICE_ORIENTATION_EVENT,
        agent.intrinsics.object_prototype,
        extra,
        0,
    )?;
    with_root(agent, event_type, |agent| {
        with_root(agent, Value::object(extra_obj), |agent| {
            let proto =
                agent.host_prototype_from_new_target(DEVICE_ORIENTATION_EVENT, new_target)?;
            events::create_event_with_extra(
                agent,
                proto,
                event_type,
                flags,
                Value::NULL,
                Value::object(extra_obj),
            )
        })
    })
}

fn dev_orient_extra(agent: &mut Agent, this: Value) -> JsResult<Rc<DeviceOrientationExtra>> {
    let extra = events::event_extra_value(agent, this)?;
    match extra
        .as_object()
        .and_then(|o| agent.host_state::<DeviceOrientationExtra>(o, DEVICE_ORIENTATION_EVENT))
    {
        Some(s) => Ok(s),
        None => agent.type_error("expected a DeviceOrientationEvent receiver"),
    }
}

fn dev_orient_alpha(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(opt_num_to_val(dev_orient_extra(agent, this)?.alpha))
}
fn dev_orient_beta(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(opt_num_to_val(dev_orient_extra(agent, this)?.beta))
}
fn dev_orient_gamma(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(opt_num_to_val(dev_orient_extra(agent, this)?.gamma))
}
fn dev_orient_absolute(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(dev_orient_extra(agent, this)?.absolute))
}

fn read_vec3_opt(
    agent: &mut Agent,
    parent: ObjectId,
    prop: &str,
    keys: [&str; 3],
) -> JsResult<Option<[Option<f64>; 3]>> {
    let v = opt_prop(agent, parent, prop)?;
    let Some(obj) = v.as_object() else {
        return Ok(None);
    };
    Ok(Some([
        read_opt_f64(agent, obj, keys[0])?,
        read_opt_f64(agent, obj, keys[1])?,
        read_opt_f64(agent, obj, keys[2])?,
    ]))
}

fn make_vec3_obj(
    agent: &mut Agent,
    vals: Option<[Option<f64>; 3]>,
    keys: [&str; 3],
) -> JsResult<Value> {
    let Some(v) = vals else {
        return Ok(Value::NULL);
    };
    let obj = agent.new_object()?;
    for (k, val) in keys.iter().zip(v.iter()) {
        set_data_prop(agent, obj, k, opt_num_to_val(*val))?;
    }
    Ok(Value::object(obj))
}

fn construct_device_motion_event(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("DeviceMotionEvent requires new");
    };
    let arg0 = required_arg(agent, args, 0)?;
    let event_type = Value::string(coerce_string(agent, arg0)?);
    let init = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let flags = events::init_options(agent, init)?;
    let mut extra = DeviceMotionExtra {
        accel: None,
        accel_gravity: None,
        rotation: None,
        interval: 0.0,
    };
    if let Some(obj) = init.as_object() {
        extra.accel = read_vec3_opt(agent, obj, "acceleration", ["x", "y", "z"])?;
        extra.accel_gravity =
            read_vec3_opt(agent, obj, "accelerationIncludingGravity", ["x", "y", "z"])?;
        extra.rotation = read_vec3_opt(agent, obj, "rotationRate", ["alpha", "beta", "gamma"])?;
        if let Some(iv) = read_opt_f64(agent, obj, "interval")? {
            extra.interval = iv;
        }
    }
    let extra_obj = agent.new_host_state(
        DEVICE_MOTION_EVENT,
        agent.intrinsics.object_prototype,
        extra,
        0,
    )?;
    with_root(agent, event_type, |agent| {
        with_root(agent, Value::object(extra_obj), |agent| {
            let proto = agent.host_prototype_from_new_target(DEVICE_MOTION_EVENT, new_target)?;
            events::create_event_with_extra(
                agent,
                proto,
                event_type,
                flags,
                Value::NULL,
                Value::object(extra_obj),
            )
        })
    })
}

fn dev_motion_extra(agent: &mut Agent, this: Value) -> JsResult<Rc<DeviceMotionExtra>> {
    let extra = events::event_extra_value(agent, this)?;
    match extra
        .as_object()
        .and_then(|o| agent.host_state::<DeviceMotionExtra>(o, DEVICE_MOTION_EVENT))
    {
        Some(s) => Ok(s),
        None => agent.type_error("expected a DeviceMotionEvent receiver"),
    }
}

fn dev_motion_accel(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = dev_motion_extra(agent, this)?;
    make_vec3_obj(agent, s.accel, ["x", "y", "z"])
}
fn dev_motion_accel_gravity(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = dev_motion_extra(agent, this)?;
    make_vec3_obj(agent, s.accel_gravity, ["x", "y", "z"])
}
fn dev_motion_rotation(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = dev_motion_extra(agent, this)?;
    make_vec3_obj(agent, s.rotation, ["alpha", "beta", "gamma"])
}
fn dev_motion_interval(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(dev_motion_extra(agent, this)?.interval))
}

fn sensor_kind_name(kind: u8) -> &'static str {
    match kind {
        0 => ACCELEROMETER,
        1 => GYROSCOPE,
        2 => MAGNETOMETER,
        3 => LINEAR_ACCELERATION_SENSOR,
        _ => GRAVITY_SENSOR,
    }
}

fn construct_sensor<const KIND: u8>(
    agent: &mut Agent,
    _: Value,
    args: &[Value],
) -> JsResult<Value> {
    let iface = sensor_kind_name(KIND);
    let Some(new_target) = agent.new_target() else {
        return agent.type_error(&format!("{iface} requires new"));
    };
    let mut frequency_hz = MAX_SENSOR_FREQUENCY_HZ;
    if let Some(&opts_v) = args.first() {
        if !opts_v.is_nullish() {
            let Some(opts_obj) = opts_v.as_object() else {
                return agent.type_error("SensorOptions must be an object");
            };
            let freq_v = opt_prop(agent, opts_obj, "frequency")?;
            if freq_v != Value::UNDEFINED {
                let f = agent.to_number(freq_v)?;
                if !f.is_finite() || f <= 0.0 {
                    return range_error(agent, "sensor frequency must be a positive finite number");
                }
                frequency_hz = f.min(MAX_SENSOR_FREQUENCY_HZ);
            }
        }
    }
    with_page(agent, |_, page| {
        page.devices.last_sensor_frequency.set(Some(frequency_hz));
        Ok(())
    })?;
    let proto = agent.host_prototype_from_new_target(iface, new_target)?;
    let state = SensorState {
        _kind: iface,
        _frequency_hz: frequency_hz,
        activated: Cell::new(false),
        has_reading: Cell::new(false),
        timestamp: Cell::new(None),
        reading: Cell::new([0.0, 0.0, 0.0]),
    };
    let inst = Value::object(agent.new_host_state(SENSOR, proto, state, 0)?);
    events::register_target(agent, inst)?;
    Ok(inst)
}

fn sensor_state(agent: &mut Agent, this: Value) -> JsResult<Rc<SensorState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a Sensor receiver");
    };
    match agent.host_state::<SensorState>(obj, SENSOR) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a Sensor receiver"),
    }
}

fn sensor_activated(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(sensor_state(agent, this)?.activated.get()))
}

fn sensor_has_reading(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(sensor_state(agent, this)?.has_reading.get()))
}

fn sensor_timestamp(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(opt_num_to_val(sensor_state(agent, this)?.timestamp.get()))
}

fn sensor_axis<const AXIS: usize>(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = sensor_state(agent, this)?;
    if !s.has_reading.get() {
        return Ok(Value::NULL);
    }
    Ok(Value::number(s.reading.get()[AXIS]))
}

fn sensor_start(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = sensor_state(agent, this)?;
    if s.activated.get() {
        return Ok(Value::UNDEFINED);
    }
    let (permitted, count, mock_reading, now_ms) = with_page(agent, |_, page| {
        Ok((
            page.devices.sensor_permission.get(),
            page.devices.active_sensor_count.get(),
            page.devices.mock_sensor_reading.get(),
            page.now.get().as_secs_f64() * 1000.0,
        ))
    })?;
    if !permitted {
        let ev = events::state_event(agent, "error", false)?;
        let _ = events::fire_at_object(agent, this, ev)?;
        return Ok(Value::UNDEFINED);
    }
    if count >= MAX_SENSORS {
        return throw_dom_exception(
            agent,
            "QuotaExceededError",
            "maximum active sensor limit reached",
        );
    }
    with_page(agent, |_, page| {
        page.devices
            .active_sensor_count
            .set(page.devices.active_sensor_count.get().saturating_add(1));
        Ok(())
    })?;
    s.activated.set(true);
    s.reading.set(mock_reading);
    s.has_reading.set(true);
    s.timestamp.set(Some(now_ms));

    let act_ev = events::state_event(agent, "activate", false)?;
    let _ = events::fire_at_object(agent, this, act_ev)?;
    let read_ev = events::state_event(agent, "reading", false)?;
    let _ = events::fire_at_object(agent, this, read_ev)?;
    Ok(Value::UNDEFINED)
}

fn sensor_stop(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = sensor_state(agent, this)?;
    if s.activated.get() {
        s.activated.set(false);
        with_page(agent, |_, page| {
            page.devices
                .active_sensor_count
                .set(page.devices.active_sensor_count.get().saturating_sub(1));
            Ok(())
        })?;
    }
    s.has_reading.set(false);
    s.timestamp.set(None);
    Ok(Value::UNDEFINED)
}

// ===========================================================================
// 5. Input & Locks (`devices.input`)
// ===========================================================================

struct GamepadState {
    data: MockGamepad,
}

struct WakeLockSentinelState {
    lock_type: String,
    released: Cell<bool>,
}

fn install_input_and_locks(agent: &mut Agent) -> JsResult<()> {
    // Gamepad
    install_interface(
        agent,
        GAMEPAD,
        None,
        illegal_constructor,
        0,
        &[
            ("id", "get id", gamepad_id),
            ("index", "get index", gamepad_index),
            ("connected", "get connected", gamepad_connected),
            ("mapping", "get mapping", gamepad_mapping),
            ("timestamp", "get timestamp", gamepad_timestamp),
            ("buttons", "get buttons", gamepad_buttons),
            ("axes", "get axes", gamepad_axes),
        ],
        |_, _| Ok(()),
    )?;

    // Keyboard Lock
    install_interface(
        agent,
        KEYBOARD,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "lock", keyboard_lock, 0)?;
            define_method(agent, proto, "unlock", keyboard_unlock, 0)
        },
    )?;

    // Wake Lock
    install_interface(
        agent,
        WAKE_LOCK_SENTINEL,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[
            ("released", "get released", wake_sentinel_released),
            ("type", "get type", wake_sentinel_type),
        ],
        |agent, proto| define_method(agent, proto, "release", wake_sentinel_release, 0),
    )?;

    install_interface(
        agent,
        WAKE_LOCK,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| define_method(agent, proto, "request", wake_lock_request, 0),
    )?;

    // Wire onto Navigator.prototype
    if let Some(nav_proto) = agent.host_interface_prototype("Navigator") {
        define_method(agent, nav_proto, "getGamepads", navigator_get_gamepads, 0)?;
        define_getter(agent, nav_proto, "keyboard", navigator_keyboard_getter)?;
        define_getter(agent, nav_proto, "wakeLock", navigator_wake_lock_getter)?;
    }

    // Pointer Lock on Element.prototype & Document.prototype
    let elem_proto = prototype(agent, "Element")?;
    define_method(
        agent,
        elem_proto,
        "requestPointerLock",
        element_request_pointer_lock,
        0,
    )?;

    let doc_proto = prototype(agent, "Document")?;
    define_method(
        agent,
        doc_proto,
        "exitPointerLock",
        document_exit_pointer_lock,
        0,
    )?;
    define_getter(
        agent,
        doc_proto,
        "pointerLockElement",
        document_pointer_lock_element,
    )?;

    Ok(())
}

fn navigator_get_gamepads(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    let list = with_page(agent, |_, page| {
        Ok(page.devices.mock_gamepads.borrow().clone())
    })?;
    let arr = agent.new_array()?;
    let proto = prototype(agent, GAMEPAD)?;
    for (i, pad) in list.into_iter().take(MAX_GAMEPADS).enumerate() {
        let gp =
            Value::object(agent.new_host_state(GAMEPAD, proto, GamepadState { data: pad }, 0)?);
        let k = agent.heap.key(&i.to_string())?;
        agent.create_data_property_or_throw(arr, k, gp)?;
    }
    Ok(Value::object(arr))
}

fn gamepad_state(agent: &mut Agent, this: Value) -> JsResult<Rc<GamepadState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a Gamepad receiver");
    };
    match agent.host_state::<GamepadState>(obj, GAMEPAD) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a Gamepad receiver"),
    }
}

fn gamepad_id(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = gamepad_state(agent, this)?;
    agent.string(&s.data.id)
}
fn gamepad_index(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        gamepad_state(agent, this)?.data.index,
    )))
}
fn gamepad_connected(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(gamepad_state(agent, this)?.data.connected))
}
fn gamepad_mapping(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = gamepad_state(agent, this)?;
    agent.string(&s.data.mapping)
}
fn gamepad_timestamp(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(gamepad_state(agent, this)?.data.timestamp))
}
fn gamepad_buttons(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = gamepad_state(agent, this)?;
    let arr = agent.new_array()?;
    for (i, b) in s.data.buttons.iter().enumerate() {
        let btn = agent.new_object()?;
        set_data_prop(agent, btn, "pressed", Value::boolean(b.pressed))?;
        set_data_prop(agent, btn, "touched", Value::boolean(b.touched))?;
        set_data_prop(agent, btn, "value", Value::number(b.value))?;
        let k = agent.heap.key(&i.to_string())?;
        agent.create_data_property_or_throw(arr, k, Value::object(btn))?;
    }
    Ok(Value::object(arr))
}
fn gamepad_axes(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = gamepad_state(agent, this)?;
    let arr = agent.new_array()?;
    for (i, &ax) in s.data.axes.iter().enumerate() {
        let k = agent.heap.key(&i.to_string())?;
        agent.create_data_property_or_throw(arr, k, Value::number(ax))?;
    }
    Ok(Value::object(arr))
}

fn current_pointer_lock_element(agent: &mut Agent) -> JsResult<Option<NodeId>> {
    let node = with_page(agent, |_, page| Ok(page.devices.pointer_lock_element.get()))?;
    let Some(node) = node else {
        return Ok(None);
    };
    let connected = with_tree_read(agent, |doc| Ok(doc.is_connected(node)))?;
    if !connected {
        with_page(agent, |_, page| {
            page.devices.pointer_lock_element.set(None);
            Ok(())
        })?;
        return Ok(None);
    }
    Ok(Some(node))
}

fn fire_document_pointer_lock_event(agent: &mut Agent, name: &str) -> JsResult<()> {
    let doc_val = with_page(agent, |_, page| Ok(page.root))?;
    let ev = events::state_event(agent, name, false)?;
    let _ = events::fire_at_node(agent, doc_val, ev)?;
    Ok(())
}

fn element_request_pointer_lock(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let (_, node) = match element_handle(agent, this) {
        Ok(h) => h,
        Err(_) => return rejected_type_error(agent, "expected an Element receiver"),
    };
    let connected = with_tree_read(agent, |doc| Ok(doc.is_connected(node)))?;
    if !connected {
        fire_document_pointer_lock_event(agent, "pointerlockerror")?;
        return rejected_dom_exception(
            agent,
            "InvalidStateError",
            "Pointer lock element must be connected to the document",
        );
    }
    if !activation::has_transient(agent) {
        fire_document_pointer_lock_event(agent, "pointerlockerror")?;
        return rejected_dom_exception(
            agent,
            "SecurityError",
            "requestPointerLock() requires transient user activation",
        );
    }
    let _ = activation::consume(agent);
    with_page(agent, |_, page| {
        page.devices.pointer_lock_element.set(Some(node));
        Ok(())
    })?;
    fire_document_pointer_lock_event(agent, "pointerlockchange")?;
    agent
        .promise_resolved_with(Value::UNDEFINED)
        .map(Value::object)
}

fn document_exit_pointer_lock(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let prev = current_pointer_lock_element(agent)?;
    if prev.is_some() {
        with_page(agent, |_, page| {
            page.devices.pointer_lock_element.set(None);
            Ok(())
        })?;
        fire_document_pointer_lock_event(agent, "pointerlockchange")?;
    }
    Ok(Value::UNDEFINED)
}

fn document_pointer_lock_element(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    match current_pointer_lock_element(agent)? {
        Some(node) => wrap_existing_node(agent, node),
        None => Ok(Value::NULL),
    }
}

fn navigator_keyboard_getter(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    if let Some(existing) = with_page(agent, |_, page| {
        Ok(page.devices.keyboard_obj.borrow().map(|(v, _)| v))
    })? {
        return Ok(existing);
    }
    let proto = prototype(agent, KEYBOARD)?;
    let obj = Value::object(agent.new_object_with(Some(proto))?);
    let root = agent.root(obj)?;
    with_page(agent, |_, page| {
        *page.devices.keyboard_obj.borrow_mut() = Some((obj, root));
        Ok(())
    })?;
    Ok(obj)
}

fn keyboard_lock(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let mut keys = Vec::new();
    if let Some(&arg) = args.first() {
        if !arg.is_nullish() {
            let Some(obj) = arg.as_object() else {
                return rejected_type_error(agent, "keyCodes must be an array of strings");
            };
            let len_v = opt_prop(agent, obj, "length")?;
            let len = agent.to_number(len_v)?;
            if !len.is_finite() || len < 0.0 || (len as usize) > MAX_LOCKED_KEYS {
                return rejected_dom_exception(
                    agent,
                    "QuotaExceededError",
                    "too many keyboard lock keyCodes",
                );
            }
            for i in 0..(len as usize) {
                let k = agent.heap.key(&i.to_string())?;
                let v = agent.get(obj, k)?;
                keys.push(to_lossy(agent, v)?);
            }
        }
    }
    with_page(agent, |_, page| {
        *page.devices.locked_keys.borrow_mut() = keys;
        Ok(())
    })?;
    agent
        .promise_resolved_with(Value::UNDEFINED)
        .map(Value::object)
}

fn keyboard_unlock(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |_, page| {
        page.devices.locked_keys.borrow_mut().clear();
        Ok(())
    })?;
    Ok(Value::UNDEFINED)
}

fn navigator_wake_lock_getter(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    if let Some(existing) = with_page(agent, |_, page| {
        Ok(page.devices.wake_lock_obj.borrow().map(|(v, _)| v))
    })? {
        return Ok(existing);
    }
    let proto = prototype(agent, WAKE_LOCK)?;
    let obj = Value::object(agent.new_object_with(Some(proto))?);
    let root = agent.root(obj)?;
    with_page(agent, |_, page| {
        *page.devices.wake_lock_obj.borrow_mut() = Some((obj, root));
        Ok(())
    })?;
    Ok(obj)
}

fn wake_lock_request(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let lock_type = match args.first().copied() {
        None | Some(Value::UNDEFINED) => "screen".to_owned(),
        Some(v) => to_lossy(agent, v)?,
    };
    if lock_type != "screen" {
        return rejected_type_error(agent, "WakeLockType must be 'screen'");
    }
    let full = with_page(agent, |_, page| {
        let count = page.devices.active_wake_locks.get();
        if count >= MAX_WAKE_LOCKS {
            return Ok(true);
        }
        page.devices.active_wake_locks.set(count.saturating_add(1));
        Ok(false)
    })?;
    if full {
        return rejected_dom_exception(
            agent,
            "QuotaExceededError",
            "maximum active wake locks reached",
        );
    }
    let proto = prototype(agent, WAKE_LOCK_SENTINEL)?;
    let state = WakeLockSentinelState {
        lock_type,
        released: Cell::new(false),
    };
    let inst = Value::object(agent.new_host_state(WAKE_LOCK_SENTINEL, proto, state, 0)?);
    events::register_target(agent, inst)?;
    agent.promise_resolved_with(inst).map(Value::object)
}

fn wake_sentinel_state(agent: &mut Agent, this: Value) -> JsResult<Rc<WakeLockSentinelState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a WakeLockSentinel receiver");
    };
    match agent.host_state::<WakeLockSentinelState>(obj, WAKE_LOCK_SENTINEL) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a WakeLockSentinel receiver"),
    }
}

fn wake_sentinel_released(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(
        wake_sentinel_state(agent, this)?.released.get(),
    ))
}

fn wake_sentinel_type(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = wake_sentinel_state(agent, this)?;
    agent.string(&s.lock_type)
}

fn wake_sentinel_release(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = wake_sentinel_state(agent, this)?;
    if !s.released.get() {
        s.released.set(true);
        with_page(agent, |_, page| {
            page.devices
                .active_wake_locks
                .set(page.devices.active_wake_locks.get().saturating_sub(1));
            Ok(())
        })?;
        let ev = events::state_event(agent, "release", false)?;
        let _ = events::fire_at_object(agent, this, ev)?;
    }
    agent
        .promise_resolved_with(Value::UNDEFINED)
        .map(Value::object)
}

// ===========================================================================
// 6. Clipboard, Web Share & File Handling (`devices.share`)
// ===========================================================================

struct ClipboardItemState {
    item: StoredClipboardItem,
}

struct LaunchParamsState {
    record: LaunchRecord,
}

fn install_clipboard_share_and_launch(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        CLIPBOARD_ITEM,
        None,
        construct_clipboard_item,
        1,
        &[
            ("types", "get types", clipboard_item_types),
            (
                "presentationStyle",
                "get presentationStyle",
                clipboard_item_presentation_style,
            ),
        ],
        |agent, proto| define_method(agent, proto, "getType", clipboard_item_get_type, 1),
    )?;

    install_interface(
        agent,
        CLIPBOARD,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "writeText", clipboard_write_text, 1)?;
            define_method(agent, proto, "readText", clipboard_read_text, 0)?;
            define_method(agent, proto, "write", clipboard_write, 1)?;
            define_method(agent, proto, "read", clipboard_read, 0)
        },
    )?;

    if let Some(nav_proto) = agent.host_interface_prototype("Navigator") {
        define_getter(agent, nav_proto, "clipboard", navigator_clipboard_getter)?;
        define_method(agent, nav_proto, "canShare", navigator_can_share, 0)?;
        define_method(agent, nav_proto, "share", navigator_share, 0)?;
    }

    install_interface(
        agent,
        LAUNCH_PARAMS,
        None,
        illegal_constructor,
        0,
        &[
            ("targetURL", "get targetURL", launch_params_target_url),
            ("files", "get files", launch_params_files),
        ],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        LAUNCH_QUEUE,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| define_method(agent, proto, "setConsumer", launch_queue_set_consumer, 1),
    )?;

    let global = agent.intrinsics.global;
    define_getter(agent, global, "launchQueue", window_launch_queue_getter)?;
    Ok(())
}

fn construct_clipboard_item(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("ClipboardItem requires new");
    };
    let items_v = required_arg(agent, args, 0)?;
    let Some(items_obj) = items_v.as_object() else {
        return agent.type_error("ClipboardItem items must be an object");
    };
    let keys = agent.own_property_keys(items_obj)?;
    if keys.is_empty() {
        return agent.type_error("ClipboardItem requires at least one entry");
    }
    if keys.len() > MAX_CLIPBOARD_TYPES {
        return range_error(agent, "ClipboardItem exceeds maximum MIME type count");
    }
    let mut entries = Vec::with_capacity(keys.len());
    let mut total_bytes: usize = 0;
    for key in keys {
        let PropertyKey::String(sid) = key else {
            continue;
        };
        let mime_type = agent.heap.string(sid).to_text();
        let val = agent.get(items_obj, key)?;
        let bytes = if let Some(blob_data) = blob::find(agent, val) {
            blob_data.bytes.clone()
        } else {
            to_lossy(agent, val)?.into_bytes()
        };
        total_bytes = match total_bytes.checked_add(bytes.len()) {
            Some(n) if n <= MAX_CLIPBOARD_BYTES => n,
            _ => return range_error(agent, "ClipboardItem exceeds maximum byte size"),
        };
        entries.push(StoredClipboardEntry { mime_type, bytes });
    }
    if entries.is_empty() {
        return agent.type_error("ClipboardItem requires at least one string-keyed entry");
    }
    let mut presentation_style = "unspecified".to_owned();
    if let Some(&opts_v) = args.get(1) {
        if !opts_v.is_nullish() {
            if let Some(opts_obj) = opts_v.as_object() {
                let ps_v = opt_prop(agent, opts_obj, "presentationStyle")?;
                if ps_v != Value::UNDEFINED {
                    let ps = to_lossy(agent, ps_v)?;
                    if !matches!(ps.as_str(), "unspecified" | "inline" | "attachment") {
                        return agent.type_error("invalid PresentationStyle");
                    }
                    presentation_style = ps;
                }
            }
        }
    }
    let proto = agent.host_prototype_from_new_target(CLIPBOARD_ITEM, new_target)?;
    let state = ClipboardItemState {
        item: StoredClipboardItem {
            entries,
            presentation_style,
        },
    };
    Ok(Value::object(agent.new_host_state(
        CLIPBOARD_ITEM,
        proto,
        state,
        0,
    )?))
}

fn clipboard_item_state(agent: &mut Agent, this: Value) -> JsResult<Rc<ClipboardItemState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a ClipboardItem receiver");
    };
    match agent.host_state::<ClipboardItemState>(obj, CLIPBOARD_ITEM) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a ClipboardItem receiver"),
    }
}

fn clipboard_item_types(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = clipboard_item_state(agent, this)?;
    let arr = agent.new_array()?;
    for (i, entry) in s.item.entries.iter().enumerate() {
        let k = agent.heap.key(&i.to_string())?;
        let v = agent.string(&entry.mime_type)?;
        agent.create_data_property_or_throw(arr, k, v)?;
    }
    Ok(Value::object(arr))
}

fn clipboard_item_presentation_style(
    agent: &mut Agent,
    this: Value,
    _: &[Value],
) -> JsResult<Value> {
    let s = clipboard_item_state(agent, this)?;
    agent.string(&s.item.presentation_style)
}

fn clipboard_item_get_type(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let s = clipboard_item_state(agent, this)?;
    let arg0 = required_arg(agent, args, 0)?;
    let mime = to_lossy(agent, arg0)?;
    match s.item.entries.iter().find(|e| e.mime_type == mime) {
        Some(entry) => {
            let b = blob::from_bytes(agent, entry.bytes.clone(), entry.mime_type.clone())?;
            agent.promise_resolved_with(b).map(Value::object)
        }
        None => rejected_dom_exception(
            agent,
            "NotFoundError",
            "requested MIME type not present in ClipboardItem",
        ),
    }
}

fn navigator_clipboard_getter(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    let gated = with_page(agent, |_, page| {
        Ok(privacy::should_gate_secure_context_member(page))
    })?;
    if gated {
        return Ok(Value::UNDEFINED);
    }
    if let Some(existing) = with_page(agent, |_, page| {
        Ok(page.devices.clipboard_obj.borrow().map(|(v, _)| v))
    })? {
        return Ok(existing);
    }
    let proto = prototype(agent, CLIPBOARD)?;
    let obj = Value::object(agent.new_object_with(Some(proto))?);
    let root = agent.root(obj)?;
    events::register_target(agent, obj)?;
    with_page(agent, |_, page| {
        *page.devices.clipboard_obj.borrow_mut() = Some((obj, root));
        Ok(())
    })?;
    Ok(obj)
}

fn clipboard_can_write(agent: &mut Agent) -> JsResult<bool> {
    let permitted = with_page(agent, |_, page| {
        Ok(page.devices.clipboard_write_permission.get())
    })?;
    Ok(permitted || activation::has_transient(agent))
}

fn clipboard_write_text(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if !clipboard_can_write(agent)? {
        return rejected_dom_exception(
            agent,
            "NotAllowedError",
            "clipboard write permission denied",
        );
    }
    let text = to_lossy(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    if text.len() > MAX_CLIPBOARD_BYTES {
        return rejected_dom_exception(
            agent,
            "QuotaExceededError",
            "clipboard payload exceeds maximum size",
        );
    }
    with_page(agent, |_, page| {
        *page.devices.clipboard_items.borrow_mut() = vec![StoredClipboardItem {
            entries: vec![StoredClipboardEntry {
                mime_type: "text/plain".to_owned(),
                bytes: text.into_bytes(),
            }],
            presentation_style: "unspecified".to_owned(),
        }];
        Ok(())
    })?;
    agent
        .promise_resolved_with(Value::UNDEFINED)
        .map(Value::object)
}

fn clipboard_read_text(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let permitted = with_page(agent, |_, page| {
        Ok(page.devices.clipboard_read_permission.get())
    })?;
    if !permitted {
        return rejected_dom_exception(
            agent,
            "NotAllowedError",
            "clipboard read permission denied",
        );
    }
    let text = with_page(agent, |_, page| {
        let items = page.devices.clipboard_items.borrow();
        for item in items.iter() {
            if let Some(entry) = item.entries.iter().find(|e| e.mime_type == "text/plain") {
                return Ok(String::from_utf8_lossy(&entry.bytes).into_owned());
            }
        }
        Ok(String::new())
    })?;
    let val = agent.string(&text)?;
    agent.promise_resolved_with(val).map(Value::object)
}

fn clipboard_write(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if !clipboard_can_write(agent)? {
        return rejected_dom_exception(
            agent,
            "NotAllowedError",
            "clipboard write permission denied",
        );
    }
    let arg = args.first().copied().unwrap_or(Value::UNDEFINED);
    let Some(arr_obj) = arg.as_object() else {
        return rejected_type_error(agent, "clipboard.write expects an array of ClipboardItem");
    };
    let len_v = opt_prop(agent, arr_obj, "length")?;
    let len = agent.to_number(len_v)?;
    if !len.is_finite() || len < 0.0 || (len as usize) > MAX_CLIPBOARD_ITEMS {
        return rejected_dom_exception(agent, "QuotaExceededError", "too many clipboard items");
    }
    let mut staged = Vec::with_capacity(len as usize);
    let mut total_bytes: usize = 0;
    for i in 0..(len as usize) {
        let k = agent.heap.key(&i.to_string())?;
        let item_v = agent.get(arr_obj, k)?;
        let Ok(state) = clipboard_item_state(agent, item_v) else {
            return rejected_type_error(
                agent,
                "clipboard.write elements must be ClipboardItem instances",
            );
        };
        for e in &state.item.entries {
            total_bytes = match total_bytes.checked_add(e.bytes.len()) {
                Some(n) if n <= MAX_CLIPBOARD_BYTES => n,
                _ => {
                    return rejected_dom_exception(
                        agent,
                        "QuotaExceededError",
                        "clipboard payload exceeds maximum size",
                    );
                }
            };
        }
        staged.push(state.item.clone());
    }
    with_page(agent, |_, page| {
        *page.devices.clipboard_items.borrow_mut() = staged;
        Ok(())
    })?;
    agent
        .promise_resolved_with(Value::UNDEFINED)
        .map(Value::object)
}

fn clipboard_read(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let permitted = with_page(agent, |_, page| {
        Ok(page.devices.clipboard_read_permission.get())
    })?;
    if !permitted {
        return rejected_dom_exception(
            agent,
            "NotAllowedError",
            "clipboard read permission denied",
        );
    }
    let items = with_page(agent, |_, page| {
        Ok(page.devices.clipboard_items.borrow().clone())
    })?;
    let arr = agent.new_array()?;
    let proto = prototype(agent, CLIPBOARD_ITEM)?;
    for (i, item) in items.into_iter().enumerate() {
        let obj = Value::object(agent.new_host_state(
            CLIPBOARD_ITEM,
            proto,
            ClipboardItemState { item },
            0,
        )?);
        let k = agent.heap.key(&i.to_string())?;
        agent.create_data_property_or_throw(arr, k, obj)?;
    }
    agent
        .promise_resolved_with(Value::object(arr))
        .map(Value::object)
}

fn is_disallowed_share_url(url: &str) -> bool {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("javascript:") || lower.starts_with("data:") || lower.starts_with("vbscript:")
}

fn validate_share_data(
    agent: &mut Agent,
    data: Value,
) -> JsResult<Result<ShareRecord, &'static str>> {
    let Some(obj) = data.as_object() else {
        return Ok(Err("ShareData must be an object"));
    };
    let mut rec = ShareRecord::default();
    let title_v = opt_prop(agent, obj, "title")?;
    if title_v != Value::UNDEFINED {
        let s = to_lossy(agent, title_v)?;
        if s.len() > MAX_SHARE_TEXT {
            return Ok(Err("ShareData.title exceeds maximum length"));
        }
        rec.title = Some(s);
    }
    let text_v = opt_prop(agent, obj, "text")?;
    if text_v != Value::UNDEFINED {
        let s = to_lossy(agent, text_v)?;
        if s.len() > MAX_SHARE_TEXT {
            return Ok(Err("ShareData.text exceeds maximum length"));
        }
        rec.text = Some(s);
    }
    let url_v = opt_prop(agent, obj, "url")?;
    if url_v != Value::UNDEFINED {
        let s = to_lossy(agent, url_v)?;
        if s.len() > MAX_SHARE_TEXT {
            return Ok(Err("ShareData.url exceeds maximum length"));
        }
        if is_disallowed_share_url(&s) {
            return Ok(Err("disallowed URL scheme in navigator.share"));
        }
        rec.url = Some(s);
    }
    if rec.title.is_none() && rec.text.is_none() && rec.url.is_none() {
        return Ok(Err("ShareData must contain at least one shareable field"));
    }
    Ok(Ok(rec))
}

fn navigator_can_share(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    let data = args.first().copied().unwrap_or(Value::UNDEFINED);
    let ok = validate_share_data(agent, data)?.is_ok();
    Ok(Value::boolean(ok))
}

fn navigator_share(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    if !activation::has_transient(agent) {
        return rejected_dom_exception(
            agent,
            "NotAllowedError",
            "navigator.share() requires transient user activation",
        );
    }
    let data = args.first().copied().unwrap_or(Value::UNDEFINED);
    let rec = match validate_share_data(agent, data)? {
        Ok(r) => r,
        Err(msg) => return rejected_type_error(agent, msg),
    };
    let _ = activation::consume(agent);
    with_page(agent, |_, page| {
        *page.devices.last_shared.borrow_mut() = Some(rec);
        Ok(())
    })?;
    agent
        .promise_resolved_with(Value::UNDEFINED)
        .map(Value::object)
}

fn window_launch_queue_getter(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    if let Some(existing) = with_page(agent, |_, page| {
        Ok(page.devices.launch_queue_obj.borrow().map(|(v, _)| v))
    })? {
        return Ok(existing);
    }
    let proto = prototype(agent, LAUNCH_QUEUE)?;
    let obj = Value::object(agent.new_object_with(Some(proto))?);
    let root = agent.root(obj)?;
    with_page(agent, |_, page| {
        *page.devices.launch_queue_obj.borrow_mut() = Some((obj, root));
        Ok(())
    })?;
    Ok(obj)
}

fn make_launch_params(agent: &mut Agent, record: &LaunchRecord) -> JsResult<Value> {
    let proto = prototype(agent, LAUNCH_PARAMS)?;
    Ok(Value::object(agent.new_host_state(
        LAUNCH_PARAMS,
        proto,
        LaunchParamsState {
            record: record.clone(),
        },
        0,
    )?))
}

fn launch_params_state(agent: &mut Agent, this: Value) -> JsResult<Rc<LaunchParamsState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a LaunchParams receiver");
    };
    match agent.host_state::<LaunchParamsState>(obj, LAUNCH_PARAMS) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a LaunchParams receiver"),
    }
}

fn launch_params_target_url(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = launch_params_state(agent, this)?;
    match &s.record.target_url {
        Some(u) => agent.string(u),
        None => Ok(Value::NULL),
    }
}

fn launch_params_files(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = launch_params_state(agent, this)?;
    let arr = agent.new_array()?;
    for (i, name) in s.record.files.iter().enumerate() {
        let handle = agent.new_object()?;
        let kind_v = agent.string("file")?;
        let name_v = agent.string(name)?;
        set_data_prop(agent, handle, "kind", kind_v)?;
        set_data_prop(agent, handle, "name", name_v)?;
        let k = agent.heap.key(&i.to_string())?;
        agent.create_data_property_or_throw(arr, k, Value::object(handle))?;
    }
    Ok(Value::object(arr))
}

fn launch_queue_set_consumer(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let cb = required_arg(agent, args, 0)?;
    if !agent.is_callable(cb) {
        return agent.type_error("LaunchConsumer must be callable");
    }
    let root = agent.root(cb)?;
    let (old_root, pending) = with_page(agent, |_, page| {
        let old = page
            .devices
            .launch_consumer
            .borrow_mut()
            .replace((cb, root))
            .map(|(_, r)| r);
        let pending = std::mem::take(&mut *page.devices.launch_queue.borrow_mut());
        Ok((old, pending))
    })?;
    if let Some(old) = old_root {
        agent.unroot(old);
    }
    for rec in pending {
        let params = make_launch_params(agent, &rec)?;
        let _ = agent.call(cb, Value::UNDEFINED, &[params])?;
    }
    Ok(Value::UNDEFINED)
}

// ===========================================================================
// 7. Hardware APIs Privacy Policy (`devices.hardware`)
// ===========================================================================

fn apply_hardware_policy_surfaces(agent: &mut Agent, policy: HardwareApiPolicy) -> JsResult<()> {
    let nav_proto = agent.host_interface_prototype("Navigator");
    let global = agent.intrinsics.global;
    match policy {
        HardwareApiPolicy::Disabled => {
            if let Some(nav) = nav_proto {
                for name in ["usb", "bluetooth", "hid", "serial"] {
                    let key = agent.heap.key(name)?;
                    let _ = agent.delete(nav, key)?;
                }
            }
            let ndef_key = agent.heap.key(NDEF_READER)?;
            let _ = agent.delete(global, ndef_key)?;
        }
        HardwareApiPolicy::BlockWithError => {
            if let Some(nav) = nav_proto {
                define_getter(agent, nav, "usb", hardware_usb_getter)?;
                define_getter(agent, nav, "bluetooth", hardware_bluetooth_getter)?;
                define_getter(agent, nav, "hid", hardware_hid_getter)?;
                define_getter(agent, nav, "serial", hardware_serial_getter)?;
            }
            if agent.host_interface_prototype(NDEF_READER).is_none() {
                install_interface(
                    agent,
                    NDEF_READER,
                    Some(events::TARGET),
                    construct_ndef_reader,
                    0,
                    &[],
                    |agent, proto| {
                        define_method(agent, proto, "scan", hardware_blocked_reject, 0)?;
                        define_method(agent, proto, "write", hardware_blocked_reject, 1)
                    },
                )?;
            } else {
                let ctor = constructor_of(agent, NDEF_READER)?;
                let key = agent.heap.key(NDEF_READER)?;
                agent.define_property_or_throw(
                    global,
                    key,
                    PropertyDescriptor::data_with(Value::object(ctor), true, false, true),
                )?;
            }
        }
    }
    Ok(())
}

fn hardware_blocked_reject(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    rejected_dom_exception(
        agent,
        "SecurityError",
        "Hardware API is blocked by Rustic privacy policy (ADR 0115)",
    )
}

fn make_blocked_hardware_object(agent: &mut Agent, methods: &[&str]) -> JsResult<Value> {
    let obj = agent.new_object()?;
    for &m in methods {
        define_method(agent, obj, m, hardware_blocked_reject, 0)?;
    }
    Ok(Value::object(obj))
}

fn hardware_usb_getter(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    make_blocked_hardware_object(agent, &["requestDevice", "getDevices"])
}

fn hardware_bluetooth_getter(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    make_blocked_hardware_object(agent, &["requestDevice", "getAvailability"])
}

fn hardware_hid_getter(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    make_blocked_hardware_object(agent, &["requestDevice", "getDevices"])
}

fn hardware_serial_getter(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    make_blocked_hardware_object(agent, &["requestPort", "getPorts"])
}

fn construct_ndef_reader(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("NDEFReader requires new");
    };
    let proto = agent.host_prototype_from_new_target(NDEF_READER, new_target)?;
    let obj = Value::object(agent.new_object_with(Some(proto))?);
    events::register_target(agent, obj)?;
    Ok(obj)
}

// ===========================================================================
// 8. Web Speech (`devices.speech`)
// ===========================================================================

struct UtteranceState {
    text: RefCell<String>,
    lang: RefCell<String>,
    pitch: Cell<f64>,
    rate: Cell<f64>,
    volume: Cell<f64>,
}

struct SpeechRecognitionState {
    lang: RefCell<String>,
    continuous: Cell<bool>,
    interim_results: Cell<bool>,
    max_alternatives: Cell<u32>,
    active: Cell<bool>,
}

fn install_speech(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        SPEECH_SYNTHESIS_UTTERANCE,
        Some(events::TARGET),
        construct_utterance,
        0,
        &[("voice", "get voice", return_null)],
        |agent, proto| {
            define_accessor(agent, proto, "text", utt_get_text, utt_set_text)?;
            define_accessor(agent, proto, "lang", utt_get_lang, utt_set_lang)?;
            define_accessor(agent, proto, "pitch", utt_get_pitch, utt_set_pitch)?;
            define_accessor(agent, proto, "rate", utt_get_rate, utt_set_rate)?;
            define_accessor(agent, proto, "volume", utt_get_volume, utt_set_volume)
        },
    )?;

    install_interface(
        agent,
        SPEECH_SYNTHESIS,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[
            ("speaking", "get speaking", synth_speaking),
            ("pending", "get pending", synth_pending),
            ("paused", "get paused", synth_paused),
        ],
        |agent, proto| {
            define_method(agent, proto, "speak", synth_speak, 1)?;
            define_method(agent, proto, "cancel", synth_cancel, 0)?;
            define_method(agent, proto, "pause", synth_pause, 0)?;
            define_method(agent, proto, "resume", synth_resume, 0)?;
            define_method(agent, proto, "getVoices", synth_get_voices, 0)
        },
    )?;

    let global = agent.intrinsics.global;
    define_getter(
        agent,
        global,
        "speechSynthesis",
        window_speech_synthesis_getter,
    )?;

    install_interface(
        agent,
        SPEECH_RECOGNITION,
        Some(events::TARGET),
        construct_speech_recognition,
        0,
        &[],
        |agent, proto| {
            define_accessor(agent, proto, "lang", rec_get_lang, rec_set_lang)?;
            define_accessor(
                agent,
                proto,
                "continuous",
                rec_get_continuous,
                rec_set_continuous,
            )?;
            define_accessor(
                agent,
                proto,
                "interimResults",
                rec_get_interim,
                rec_set_interim,
            )?;
            define_accessor(
                agent,
                proto,
                "maxAlternatives",
                rec_get_max_alt,
                rec_set_max_alt,
            )?;
            define_method(agent, proto, "start", rec_start, 0)?;
            define_method(agent, proto, "stop", rec_stop, 0)?;
            define_method(agent, proto, "abort", rec_abort, 0)
        },
    )
}

fn construct_utterance(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("SpeechSynthesisUtterance requires new");
    };
    let text = match args.first().copied() {
        None | Some(Value::UNDEFINED) => String::new(),
        Some(v) => {
            let s = to_lossy(agent, v)?;
            if s.len() > MAX_SPEECH_TEXT {
                return range_error(
                    agent,
                    "SpeechSynthesisUtterance text exceeds maximum length",
                );
            }
            s
        }
    };
    let proto = agent.host_prototype_from_new_target(SPEECH_SYNTHESIS_UTTERANCE, new_target)?;
    let state = UtteranceState {
        text: RefCell::new(text),
        lang: RefCell::new(String::new()),
        pitch: Cell::new(1.0),
        rate: Cell::new(1.0),
        volume: Cell::new(1.0),
    };
    let inst = Value::object(agent.new_host_state(SPEECH_SYNTHESIS_UTTERANCE, proto, state, 0)?);
    events::register_target(agent, inst)?;
    Ok(inst)
}

fn utt_state(agent: &mut Agent, this: Value) -> JsResult<Rc<UtteranceState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a SpeechSynthesisUtterance receiver");
    };
    match agent.host_state::<UtteranceState>(obj, SPEECH_SYNTHESIS_UTTERANCE) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a SpeechSynthesisUtterance receiver"),
    }
}

fn utt_get_text(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = utt_state(agent, this)?;
    let text = s.text.borrow().clone();
    agent.string(&text)
}
fn utt_set_text(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let s = utt_state(agent, this)?;
    let val = to_lossy(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    if val.len() > MAX_SPEECH_TEXT {
        return range_error(
            agent,
            "SpeechSynthesisUtterance text exceeds maximum length",
        );
    }
    *s.text.borrow_mut() = val;
    Ok(Value::UNDEFINED)
}
fn utt_get_lang(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = utt_state(agent, this)?;
    let lang = s.lang.borrow().clone();
    agent.string(&lang)
}
fn utt_set_lang(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let s = utt_state(agent, this)?;
    *s.lang.borrow_mut() = to_lossy(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    Ok(Value::UNDEFINED)
}
fn utt_get_pitch(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(utt_state(agent, this)?.pitch.get()))
}
fn utt_set_pitch(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let s = utt_state(agent, this)?;
    let n = agent.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
    if n.is_finite() {
        s.pitch.set(n.clamp(0.0, 2.0));
    }
    Ok(Value::UNDEFINED)
}
fn utt_get_rate(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(utt_state(agent, this)?.rate.get()))
}
fn utt_set_rate(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let s = utt_state(agent, this)?;
    let n = agent.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
    if n.is_finite() {
        s.rate.set(n.clamp(0.1, 10.0));
    }
    Ok(Value::UNDEFINED)
}
fn utt_get_volume(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(utt_state(agent, this)?.volume.get()))
}
fn utt_set_volume(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let s = utt_state(agent, this)?;
    let n = agent.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
    if n.is_finite() {
        s.volume.set(n.clamp(0.0, 1.0));
    }
    Ok(Value::UNDEFINED)
}

fn window_speech_synthesis_getter(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    if let Some(existing) = with_page(agent, |_, page| {
        Ok(page.devices.speech_synthesis_obj.borrow().map(|(v, _)| v))
    })? {
        return Ok(existing);
    }
    let proto = prototype(agent, SPEECH_SYNTHESIS)?;
    let obj = Value::object(agent.new_object_with(Some(proto))?);
    let root = agent.root(obj)?;
    events::register_target(agent, obj)?;
    with_page(agent, |_, page| {
        *page.devices.speech_synthesis_obj.borrow_mut() = Some((obj, root));
        Ok(())
    })?;
    Ok(obj)
}

fn synth_speaking(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |_, page| {
        Ok(Value::boolean(page.devices.speech_speaking.get()))
    })
}

fn synth_pending(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |_, page| {
        Ok(Value::boolean(page.devices.speech_queue.borrow().len() > 1))
    })
}

fn synth_paused(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |_, page| {
        Ok(Value::boolean(page.devices.speech_paused.get()))
    })
}

fn synth_speak(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let utt_v = required_arg(agent, args, 0)?;
    let s = utt_state(agent, utt_v)?;
    let text = s.text.borrow().clone();
    let full = with_page(agent, |_, page| {
        let mut q = page.devices.speech_queue.borrow_mut();
        if q.len() >= MAX_SPEECH_QUEUE {
            return Ok(true);
        }
        q.push(text);
        page.devices.speech_speaking.set(true);
        Ok(false)
    })?;
    if full {
        return throw_dom_exception(
            agent,
            "QuotaExceededError",
            "speechSynthesis queue capacity reached",
        );
    }
    Ok(Value::UNDEFINED)
}

fn synth_cancel(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |_, page| {
        page.devices.speech_queue.borrow_mut().clear();
        page.devices.speech_speaking.set(false);
        page.devices.speech_paused.set(false);
        Ok(())
    })?;
    Ok(Value::UNDEFINED)
}

fn synth_pause(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |_, page| {
        if page.devices.speech_speaking.get() {
            page.devices.speech_paused.set(true);
        }
        Ok(())
    })?;
    Ok(Value::UNDEFINED)
}

fn synth_resume(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |_, page| {
        page.devices.speech_paused.set(false);
        Ok(())
    })?;
    Ok(Value::UNDEFINED)
}

fn synth_get_voices(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let arr = agent.new_array()?;
    let voice = agent.new_object()?;
    let name_v = agent.string("Rustic Default")?;
    let lang_v = agent.string("en-US")?;
    let uri_v = agent.string("rustic-default")?;
    set_data_prop(agent, voice, "name", name_v)?;
    set_data_prop(agent, voice, "lang", lang_v)?;
    set_data_prop(agent, voice, "voiceURI", uri_v)?;
    set_data_prop(agent, voice, "localService", Value::TRUE)?;
    set_data_prop(agent, voice, "default", Value::TRUE)?;
    let k0 = agent.heap.key("0")?;
    agent.create_data_property_or_throw(arr, k0, Value::object(voice))?;
    Ok(Value::object(arr))
}

fn construct_speech_recognition(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("SpeechRecognition requires new");
    };
    let proto = agent.host_prototype_from_new_target(SPEECH_RECOGNITION, new_target)?;
    let state = SpeechRecognitionState {
        lang: RefCell::new(String::new()),
        continuous: Cell::new(false),
        interim_results: Cell::new(false),
        max_alternatives: Cell::new(1),
        active: Cell::new(false),
    };
    let inst = Value::object(agent.new_host_state(SPEECH_RECOGNITION, proto, state, 0)?);
    events::register_target(agent, inst)?;
    Ok(inst)
}

fn rec_state(agent: &mut Agent, this: Value) -> JsResult<Rc<SpeechRecognitionState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a SpeechRecognition receiver");
    };
    match agent.host_state::<SpeechRecognitionState>(obj, SPEECH_RECOGNITION) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a SpeechRecognition receiver"),
    }
}

fn rec_get_lang(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = rec_state(agent, this)?;
    let l = s.lang.borrow().clone();
    agent.string(&l)
}
fn rec_set_lang(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let s = rec_state(agent, this)?;
    *s.lang.borrow_mut() = to_lossy(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    Ok(Value::UNDEFINED)
}
fn rec_get_continuous(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(rec_state(agent, this)?.continuous.get()))
}
fn rec_set_continuous(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let s = rec_state(agent, this)?;
    s.continuous
        .set(agent.to_boolean(args.first().copied().unwrap_or(Value::UNDEFINED)));
    Ok(Value::UNDEFINED)
}
fn rec_get_interim(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(
        rec_state(agent, this)?.interim_results.get(),
    ))
}
fn rec_set_interim(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let s = rec_state(agent, this)?;
    s.interim_results
        .set(agent.to_boolean(args.first().copied().unwrap_or(Value::UNDEFINED)));
    Ok(Value::UNDEFINED)
}
fn rec_get_max_alt(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        rec_state(agent, this)?.max_alternatives.get(),
    )))
}
fn rec_set_max_alt(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let s = rec_state(agent, this)?;
    let n = agent.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
    if n.is_finite() && n >= 1.0 && n <= f64::from(u32::MAX) {
        s.max_alternatives.set(n.trunc() as u32);
    }
    Ok(Value::UNDEFINED)
}

fn rec_start(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = rec_state(agent, this)?;
    if s.active.get() {
        return throw_dom_exception(
            agent,
            "InvalidStateError",
            "SpeechRecognition has already started",
        );
    }
    let permitted = with_page(agent, |_, page| {
        Ok(page.devices.speech_recognition_permission.get())
    })?;
    if !permitted {
        let ev = events::state_event(agent, "error", false)?;
        if let Some(ev_obj) = ev.as_object() {
            let code = agent.string("not-allowed")?;
            set_data_prop(agent, ev_obj, "error", code)?;
        }
        let _ = events::fire_at_object(agent, this, ev)?;
        return Ok(Value::UNDEFINED);
    }
    s.active.set(true);
    let ev = events::state_event(agent, "start", false)?;
    let _ = events::fire_at_object(agent, this, ev)?;
    Ok(Value::UNDEFINED)
}

fn rec_stop(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = rec_state(agent, this)?;
    if s.active.get() {
        s.active.set(false);
        let ev = events::state_event(agent, "end", false)?;
        let _ = events::fire_at_object(agent, this, ev)?;
    }
    Ok(Value::UNDEFINED)
}

fn rec_abort(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    rec_stop(agent, this, args)
}

// ===========================================================================
// 9. Installable Web Apps (`devices.apps`)
// ===========================================================================

struct BeforeInstallPromptExtra {
    platforms: Vec<String>,
    prompted: Cell<bool>,
    outcome: RefCell<Option<(String, String)>>,
}

fn install_apps(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        WINDOW_CONTROLS_OVERLAY,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[("visible", "get visible", wco_visible)],
        |agent, proto| define_method(agent, proto, "getTitlebarAreaRect", wco_get_rect, 0),
    )?;

    if let Some(nav_proto) = agent.host_interface_prototype("Navigator") {
        define_getter(
            agent,
            nav_proto,
            "windowControlsOverlay",
            navigator_wco_getter,
        )?;
    }

    install_interface(
        agent,
        BEFORE_INSTALL_PROMPT_EVENT,
        Some("Event"),
        construct_before_install_prompt,
        1,
        &[
            ("platforms", "get platforms", bip_platforms),
            ("userChoice", "get userChoice", bip_user_choice),
        ],
        |agent, proto| define_method(agent, proto, "prompt", bip_prompt, 0),
    )
}

fn navigator_wco_getter(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    if let Some(existing) = with_page(agent, |_, page| {
        Ok(page
            .devices
            .window_controls_overlay_obj
            .borrow()
            .map(|(v, _)| v))
    })? {
        return Ok(existing);
    }
    let proto = prototype(agent, WINDOW_CONTROLS_OVERLAY)?;
    let obj = Value::object(agent.new_object_with(Some(proto))?);
    let root = agent.root(obj)?;
    events::register_target(agent, obj)?;
    with_page(agent, |_, page| {
        *page.devices.window_controls_overlay_obj.borrow_mut() = Some((obj, root));
        Ok(())
    })?;
    Ok(obj)
}

fn wco_visible(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |_, page| {
        Ok(Value::boolean(page.devices.wco_visible.get()))
    })
}

fn wco_get_rect(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let rect = with_page(agent, |_, page| {
        if page.devices.wco_visible.get() {
            Ok(page.devices.wco_rect.get())
        } else {
            Ok([0.0, 0.0, 0.0, 0.0])
        }
    })?;
    dom_rect::new_mutable(agent, rect)
}

fn construct_before_install_prompt(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("BeforeInstallPromptEvent requires new");
    };
    let arg0 = required_arg(agent, args, 0)?;
    let event_type = Value::string(coerce_string(agent, arg0)?);
    let init = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let flags = events::init_options(agent, init)?;
    let mut platforms = vec!["web".to_owned()];
    if let Some(obj) = init.as_object() {
        let p_v = opt_prop(agent, obj, "platforms")?;
        if let Some(p_obj) = p_v.as_object() {
            let len_v = opt_prop(agent, p_obj, "length")?;
            let len = (agent.to_number(len_v).unwrap_or(0.0).max(0.0) as usize).min(16);
            platforms.clear();
            for i in 0..len {
                let k = agent.heap.key(&i.to_string())?;
                let v = agent.get(p_obj, k)?;
                platforms.push(to_lossy(agent, v)?);
            }
        }
    }
    let extra_obj = agent.new_host_state(
        BEFORE_INSTALL_PROMPT_EVENT,
        agent.intrinsics.object_prototype,
        BeforeInstallPromptExtra {
            platforms,
            prompted: Cell::new(false),
            outcome: RefCell::new(None),
        },
        0,
    )?;
    with_root(agent, event_type, |agent| {
        with_root(agent, Value::object(extra_obj), |agent| {
            let proto =
                agent.host_prototype_from_new_target(BEFORE_INSTALL_PROMPT_EVENT, new_target)?;
            events::create_event_with_extra(
                agent,
                proto,
                event_type,
                flags,
                Value::NULL,
                Value::object(extra_obj),
            )
        })
    })
}

fn bip_extra(agent: &mut Agent, this: Value) -> JsResult<Rc<BeforeInstallPromptExtra>> {
    let extra = events::event_extra_value(agent, this)?;
    match extra
        .as_object()
        .and_then(|o| agent.host_state::<BeforeInstallPromptExtra>(o, BEFORE_INSTALL_PROMPT_EVENT))
    {
        Some(s) => Ok(s),
        None => agent.type_error("expected a BeforeInstallPromptEvent receiver"),
    }
}

fn bip_platforms(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = bip_extra(agent, this)?;
    let arr = agent.new_array()?;
    for (i, p) in s.platforms.iter().enumerate() {
        let k = agent.heap.key(&i.to_string())?;
        let v = agent.string(p)?;
        agent.create_data_property_or_throw(arr, k, v)?;
    }
    Ok(Value::object(arr))
}

fn make_choice_object(agent: &mut Agent, outcome: &str, platform: &str) -> JsResult<Value> {
    let obj = agent.new_object()?;
    let o_v = agent.string(outcome)?;
    let p_v = agent.string(platform)?;
    set_data_prop(agent, obj, "outcome", o_v)?;
    set_data_prop(agent, obj, "platform", p_v)?;
    Ok(Value::object(obj))
}

fn bip_user_choice(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = bip_extra(agent, this)?;
    let (outcome, platform) = match s.outcome.borrow().as_ref() {
        Some((o, p)) => (o.clone(), p.clone()),
        None => {
            let accepted = with_page(agent, |_, page| {
                Ok(page.devices.install_prompt_accepted.get())
            })?;
            if accepted {
                (
                    "accepted".to_owned(),
                    s.platforms
                        .first()
                        .cloned()
                        .unwrap_or_else(|| "web".to_owned()),
                )
            } else {
                ("dismissed".to_owned(), String::new())
            }
        }
    };
    let obj = make_choice_object(agent, &outcome, &platform)?;
    agent.promise_resolved_with(obj).map(Value::object)
}

fn bip_prompt(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = bip_extra(agent, this)?;
    if s.prompted.get() {
        return rejected_dom_exception(
            agent,
            "InvalidStateError",
            "BeforeInstallPromptEvent.prompt() has already been called",
        );
    }
    if !activation::has_transient(agent) {
        return rejected_dom_exception(
            agent,
            "NotAllowedError",
            "BeforeInstallPromptEvent.prompt() requires transient user activation",
        );
    }
    let _ = activation::consume(agent);
    s.prompted.set(true);
    let accepted = with_page(agent, |_, page| {
        Ok(page.devices.install_prompt_accepted.get())
    })?;
    let (outcome, platform) = if accepted {
        (
            "accepted".to_owned(),
            s.platforms
                .first()
                .cloned()
                .unwrap_or_else(|| "web".to_owned()),
        )
    } else {
        ("dismissed".to_owned(), String::new())
    };
    *s.outcome.borrow_mut() = Some((outcome.clone(), platform.clone()));
    let obj = make_choice_object(agent, &outcome, &platform)?;
    agent.promise_resolved_with(obj).map(Value::object)
}
