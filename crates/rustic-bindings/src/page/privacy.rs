//! Privacy, anti-fingerprinting, and `[SecureContext]` bindings (M10
//! `security.privacy`, TD-263):
//! - `PrivacySettings` with per-session-per-site deterministic farbling seed
//! - Deterministic sparse ±1 LSB RGBA canvas pixel farbling (`farble_rgba`)
//! - `navigator.globalPrivacyControl` (default `true`, W3C GPC §4)
//! - Bucketed `navigator.hardwareConcurrency` (default `4`) and
//!   `navigator.deviceMemory` (default `4.0` GiB)
//! - Empty `navigator.plugins` (`PluginArray`) and `navigator.mimeTypes`
//!   (`MimeTypeArray`)
//! - `window.isSecureContext` / `self.isSecureContext` (W3C Secure Contexts §3)
//!   and `[SecureContext]` gating for `window.caches`, `navigator.serviceWorker`,
//!   and `navigator.storage` when a document URL is attached.

use rustic_js::runtime::{Agent, JsResult, PropertyDescriptor, Value};
use rustic_net::mixed_content::is_secure_context as net_is_secure_context;
use rustic_storage::sha256;
use rustic_url::Url;

use super::events::define_method;
use super::{illegal_constructor, install_interface, prototype, with_page};

const PLUGIN_ARRAY: &str = "PluginArray";
const MIME_TYPE_ARRAY: &str = "MimeTypeArray";

/// Per-page privacy and anti-fingerprinting configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct PrivacySettings {
    /// Deterministic 256-bit seed derived from `(session_seed, top_level_site)`.
    pub farble_seed: [u8; 32],
    /// Whether canvas pixel readback (`getImageData`, `toDataURL`, `toBlob`,
    /// `convertToBlob`) applies deterministic sparse ±1 LSB farbling.
    ///
    /// Defaults to `false` in [`PrivacySettings::default`] so deterministic
    /// unit/reftest pixel comparisons remain exact; browser sessions enable
    /// farbling via [`PrivacySettings::standard_privacy`].
    pub farbling: bool,
    /// Value exposed by `navigator.globalPrivacyControl` (default `true`).
    pub global_privacy_control: bool,
    /// Bucketed value exposed by `navigator.hardwareConcurrency` (default `4`).
    pub hardware_concurrency_bucket: u32,
    /// Bucketed value exposed by `navigator.deviceMemory` in GiB (default `4.0`).
    pub device_memory_bucket_gib: f64,
}

impl Default for PrivacySettings {
    fn default() -> Self {
        Self {
            farble_seed: [0u8; 32],
            farbling: false,
            global_privacy_control: true,
            hardware_concurrency_bucket: 4,
            device_memory_bucket_gib: 4.0,
        }
    }
}

impl PrivacySettings {
    /// Standard browser privacy configuration with deterministic per-session,
    /// per-site canvas farbling, GPC enabled, and bucketed navigator surfaces.
    pub fn standard_privacy(session_seed: [u8; 32], top_level_site: &str) -> Self {
        Self {
            farble_seed: derive_site_farble_seed(session_seed, top_level_site),
            farbling: true,
            global_privacy_control: true,
            hardware_concurrency_bucket: 4,
            device_memory_bucket_gib: 4.0,
        }
    }
}

/// Derive a deterministic 256-bit per-session, per-site farbling seed using
/// domain-separated SHA-256 over `(session_seed, top_level_site)`.
pub fn derive_site_farble_seed(session_seed: [u8; 32], top_level_site: &str) -> [u8; 32] {
    let mut input = Vec::with_capacity(17 + 32 + top_level_site.len());
    input.extend_from_slice(b"rustic-farble-v1\0");
    input.extend_from_slice(&session_seed);
    input.extend_from_slice(top_level_site.as_bytes());
    sha256(&input)
}

/// Deterministically perturb a sparse subset of non-transparent RGBA8 pixels by
/// at most ±1 LSB on one RGB channel, keyed by `seed`.
///
/// Properties:
/// - Deterministic: identical `(pixels, width, height, seed)` always yields
///   identical output.
/// - Bounded visual impact: at most one RGB channel changes by ±1 per selected
///   pixel; alpha is never modified, and fully transparent pixels (`alpha == 0`)
///   are untouched.
/// - Cross-site divergence: different seeds select different pixel subsets and
///   ±1 directions.
pub fn farble_rgba(pixels: &mut [u8], width: u32, height: u32, seed: [u8; 32]) {
    if width == 0 || height == 0 {
        return;
    }
    let Some(expected_pixels) = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
    else {
        return;
    };
    let pixel_count = expected_pixels.min(pixels.len() / 4);
    if pixel_count == 0 {
        return;
    }

    let k0 = u64::from_le_bytes([
        seed[0], seed[1], seed[2], seed[3], seed[4], seed[5], seed[6], seed[7],
    ]);
    let k1 = u64::from_le_bytes([
        seed[8], seed[9], seed[10], seed[11], seed[12], seed[13], seed[14], seed[15],
    ]);
    let k2 = u64::from_le_bytes([
        seed[16], seed[17], seed[18], seed[19], seed[20], seed[21], seed[22], seed[23],
    ]);
    let k3 = u64::from_le_bytes([
        seed[24], seed[25], seed[26], seed[27], seed[28], seed[29], seed[30], seed[31],
    ]);
    let w64 = u64::from(width);
    // Perturb ~12.5% of non-transparent pixels on normal canvases; on tiny
    // canvases (<= 8 pixels) perturb every non-transparent pixel so cross-site
    // divergence is guaranteed even on 1x1 or 2x2 probes.
    let sparse_mask: u64 = if pixel_count <= 8 { 0 } else { 0x07 };

    for idx in 0..pixel_count {
        let base = idx * 4;
        if pixels[base + 3] == 0 {
            continue;
        }
        let idx64 = idx as u64;
        let x = idx64 % w64;
        let y = idx64 / w64;
        let h = splitmix64(
            k0 ^ x.wrapping_mul(0x9E37_79B9_7F4A_7C15)
                ^ k1.rotate_left(17)
                ^ y.wrapping_mul(0xBF58_476D_1CE4_E5B9)
                ^ k2.rotate_right(11)
                ^ k3,
        );
        if (h & sparse_mask) != 0 {
            continue;
        }
        let channel = ((h >> 8) as usize) % 3;
        let add_one = ((h >> 16) & 1) == 0;
        let current = pixels[base + channel];
        pixels[base + channel] = if current == 0 {
            1
        } else if current == 255 {
            254
        } else if add_one {
            current + 1
        } else {
            current - 1
        };
    }
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Per-page privacy and secure-context state stored on [`super::Page`].
#[derive(Debug, Default)]
pub(super) struct PrivacyState {
    pub(super) settings: PrivacySettings,
    /// Explicitly attached document URL and optional parent secure-context flag.
    pub(super) document_url: Option<(Url, Option<bool>)>,
    plugins: Option<Value>,
    mime_types: Option<Value>,
    original_caches_getter: Option<Value>,
}

/// Install `PluginArray`, `MimeTypeArray`, fingerprinting-reduced `Navigator`
/// getters, and `[SecureContext]` gating for `window.caches`.
pub(super) fn install(agent: &mut Agent) -> JsResult<PrivacyState> {
    install_interface(
        agent,
        PLUGIN_ARRAY,
        None,
        illegal_constructor,
        0,
        &[("length", "get length", empty_collection_length)],
        |agent, proto| {
            define_method(agent, proto, "item", empty_collection_null, 1)?;
            define_method(agent, proto, "namedItem", empty_collection_null, 1)?;
            define_method(agent, proto, "refresh", empty_collection_undefined, 0)
        },
    )?;

    install_interface(
        agent,
        MIME_TYPE_ARRAY,
        None,
        illegal_constructor,
        0,
        &[("length", "get length", empty_collection_length)],
        |agent, proto| {
            define_method(agent, proto, "item", empty_collection_null, 1)?;
            define_method(agent, proto, "namedItem", empty_collection_null, 1)
        },
    )?;

    let plugins_proto = prototype(agent, PLUGIN_ARRAY)?;
    let plugins = Value::object(agent.new_object_with(Some(plugins_proto))?);
    agent.root(plugins)?;

    let mime_proto = prototype(agent, MIME_TYPE_ARRAY)?;
    let mime_types = Value::object(agent.new_object_with(Some(mime_proto))?);
    agent.root(mime_types)?;

    let nav_proto = prototype(agent, "Navigator")?;
    for (name, getter) in [
        (
            "globalPrivacyControl",
            navigator_gpc as rustic_js::runtime::NativeFn,
        ),
        ("hardwareConcurrency", navigator_hardware_concurrency),
        ("deviceMemory", navigator_device_memory),
        ("plugins", navigator_plugins),
        ("mimeTypes", navigator_mime_types),
    ] {
        let get = Value::object(agent.new_native_function(getter, &format!("get {name}"), 0)?);
        let key = agent.heap.key(name)?;
        agent.define_property_or_throw(
            nav_proto,
            key,
            PropertyDescriptor::accessor(get, Value::UNDEFINED, true, true),
        )?;
    }

    let original_caches_getter = wrap_caches_getter(agent)?;

    Ok(PrivacyState {
        settings: PrivacySettings::default(),
        document_url: None,
        plugins: Some(plugins),
        mime_types: Some(mime_types),
        original_caches_getter,
    })
}

/// Install `self.isSecureContext` and `[SecureContext]` gating for `caches` on
/// a worker realm.
pub(super) fn install_worker(agent: &mut Agent) -> JsResult<PrivacyState> {
    let global = agent.intrinsics.global;
    let get = Value::object(agent.new_native_function(
        is_secure_context_getter,
        "get isSecureContext",
        0,
    )?);
    let key = agent.heap.key("isSecureContext")?;
    agent.define_property_or_throw(
        global,
        key,
        PropertyDescriptor::accessor(get, Value::UNDEFINED, true, true),
    )?;

    let original_caches_getter = wrap_caches_getter(agent)?;

    Ok(PrivacyState {
        settings: PrivacySettings::default(),
        document_url: None,
        plugins: None,
        mime_types: None,
        original_caches_getter,
    })
}

fn wrap_caches_getter(agent: &mut Agent) -> JsResult<Option<Value>> {
    let global = agent.intrinsics.global;
    let key = agent.heap.key("caches")?;
    let existing_get = agent
        .get_own_property(global, key)?
        .and_then(|desc| desc.get)
        .filter(|v| *v != Value::UNDEFINED);
    if let Some(getter) = existing_get {
        agent.root(getter)?;
        let gated =
            Value::object(agent.new_native_function(gated_caches_getter, "get caches", 0)?);
        agent.define_property_or_throw(
            global,
            key,
            PropertyDescriptor::accessor(gated, Value::UNDEFINED, true, true),
        )?;
    }
    Ok(existing_get)
}

fn gated_caches_getter(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let original = with_page(agent, |_, page| {
        if should_gate_secure_context_member(page) {
            return Ok(None);
        }
        Ok(page.privacy.borrow().original_caches_getter)
    })?;
    match original {
        Some(getter) => agent.call(getter, this, &[]),
        None => Ok(Value::UNDEFINED),
    }
}

/// Compute whether `page` is a Secure Context (W3C Secure Contexts §3, TD-263).
pub(super) fn is_secure_context(page: &super::Page) -> bool {
    if let Some((ref url, parent_is_secure)) = page.privacy.borrow().document_url {
        return net_is_secure_context(&url.origin(), parent_is_secure);
    }
    if let Some(url) = page.fetch.borrow().as_ref().and_then(|f| f.base_url()) {
        return net_is_secure_context(&url.origin(), None);
    }
    if let Some((_, key)) = page.profile.borrow().as_ref() {
        return Url::parse(key.origin(), None)
            .is_ok_and(|url| net_is_secure_context(&url.origin(), None));
    }
    false
}

/// Whether `[SecureContext]` members (`window.caches`, `navigator.serviceWorker`,
/// `navigator.storage`) should be hidden (`undefined`) for `page`.
///
/// Active whenever a document URL has been explicitly attached via
/// [`super::set_document_url`] / [`super::set_document_url_with_parent`] and
/// the document is not a secure context.
pub(super) fn should_gate_secure_context_member(page: &super::Page) -> bool {
    page.privacy.borrow().document_url.is_some() && !is_secure_context(page)
}

/// `window.isSecureContext` / `self.isSecureContext` getter.
pub(super) fn is_secure_context_getter(
    agent: &mut Agent,
    _: Value,
    _: &[Value],
) -> JsResult<Value> {
    with_page(agent, |_, page| Ok(Value::boolean(is_secure_context(page))))
}

/// Return the page's active farbling seed if canvas farbling is enabled.
pub(super) fn active_farble_seed(agent: &mut Agent) -> JsResult<Option<[u8; 32]>> {
    with_page(agent, |_, page| {
        let state = page.privacy.borrow();
        Ok(state
            .settings
            .farbling
            .then_some(state.settings.farble_seed))
    })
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

fn navigator_gpc(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    with_page(agent, |_, page| {
        Ok(Value::boolean(
            page.privacy.borrow().settings.global_privacy_control,
        ))
    })
}

fn navigator_hardware_concurrency(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    with_page(agent, |_, page| {
        Ok(Value::number(f64::from(
            page.privacy.borrow().settings.hardware_concurrency_bucket,
        )))
    })
}

fn navigator_device_memory(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    with_page(agent, |_, page| {
        Ok(Value::number(
            page.privacy.borrow().settings.device_memory_bucket_gib,
        ))
    })
}

fn navigator_plugins(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    with_page(agent, |_, page| {
        Ok(page.privacy.borrow().plugins.unwrap_or(Value::UNDEFINED))
    })
}

fn navigator_mime_types(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    with_page(agent, |_, page| {
        Ok(page.privacy.borrow().mime_types.unwrap_or(Value::UNDEFINED))
    })
}

fn empty_collection_length(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(0.0))
}

fn empty_collection_null(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::NULL)
}

fn empty_collection_undefined(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::UNDEFINED)
}
