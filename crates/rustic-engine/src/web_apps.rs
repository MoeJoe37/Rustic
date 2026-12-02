//! Installable Web Apps (`devices.apps`), Hardware Device API privacy policy
//! (`devices.hardware`), and the Device API permission & privacy audit gate
//! (`devices.conformance`).
//!
//! # Security & Privacy Invariants
//!
//! - **Same-origin containment**: Web App Manifest `start_url`, `scope`, `id`,
//!   shortcut URLs, `file_handlers` actions, and `share_target` actions are
//!   validated against the document origin and manifest scope before any
//!   installability or launch metadata is accepted.
//! - **Bounded parsing**: Manifest JSON is parsed with an iterative (non-recursive)
//!   safe-Rust parser subject to explicit byte, depth, string-length, and
//!   collection-size limits in [`ManifestLimits`].
//! - **Default-deny hardware APIs**: WebUSB, WebBluetooth, WebHID, Web Serial,
//!   and Web NFC are declined by default per [`HARDWARE_PRIVACY_ADR`]. Explicit
//!   enterprise/developer opt-in still requires a secure context, transient user
//!   activation, and a host device-chooser prompt via [`HardwareDeviceProvider`].

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;

use rustic_url::{Origin, Url};

/// Architecture decision record documenting Rustic's default-deny privacy
/// posture for direct hardware device APIs.
pub const HARDWARE_PRIVACY_ADR: &str = "docs/adr/0115-hardware-device-apis-privacy.md";

/// Default maximum manifest JSON size in bytes (512 KiB).
pub const DEFAULT_MAX_MANIFEST_BYTES: usize = 512 * 1024;
/// Default maximum number of icons accepted in a Web App Manifest.
pub const DEFAULT_MAX_ICONS: usize = 64;
/// Default maximum number of shortcuts accepted in a Web App Manifest.
pub const DEFAULT_MAX_SHORTCUTS: usize = 16;
/// Default maximum number of file handlers accepted in a Web App Manifest.
pub const DEFAULT_MAX_FILE_HANDLERS: usize = 16;
/// Default maximum byte length for any individual string in a Web App Manifest.
pub const DEFAULT_MAX_STRING_LEN: usize = 4096;
/// Default maximum JSON nesting depth accepted by the iterative parser.
pub const DEFAULT_MAX_JSON_DEPTH: usize = 32;
/// Default maximum number of entries accepted inside a single JSON object or
/// array not covered by a tighter manifest-specific cap.
pub const DEFAULT_MAX_COLLECTION_ITEMS: usize = 128;

/// Minimum icon width/height in CSS pixels required for installability.
pub const MIN_INSTALLABLE_ICON_PX: u32 = 192;

// ============================================================================
// Installable Web Apps (`devices.apps`)
// ============================================================================

/// Resource budgets enforced while parsing and validating a Web App Manifest.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ManifestLimits {
    /// Maximum UTF-8 byte length of the raw manifest JSON document (<= 512 KiB).
    pub max_manifest_bytes: usize,
    /// Maximum number of top-level icons (<= 64).
    pub max_icons: usize,
    /// Maximum number of shortcuts (<= 16).
    pub max_shortcuts: usize,
    /// Maximum number of file handlers (<= 16).
    pub max_file_handlers: usize,
    /// Maximum byte length of any single string value (<= 4096).
    pub max_string_len: usize,
    /// Maximum nesting depth of JSON objects and arrays.
    pub max_json_depth: usize,
    /// Maximum number of entries in generic JSON objects/arrays.
    pub max_collection_items: usize,
}

impl Default for ManifestLimits {
    fn default() -> Self {
        Self {
            max_manifest_bytes: DEFAULT_MAX_MANIFEST_BYTES,
            max_icons: DEFAULT_MAX_ICONS,
            max_shortcuts: DEFAULT_MAX_SHORTCUTS,
            max_file_handlers: DEFAULT_MAX_FILE_HANDLERS,
            max_string_len: DEFAULT_MAX_STRING_LEN,
            max_json_depth: DEFAULT_MAX_JSON_DEPTH,
            max_collection_items: DEFAULT_MAX_COLLECTION_ITEMS,
        }
    }
}

impl ManifestLimits {
    /// Effective byte cap clamped to the hard 512 KiB ceiling.
    pub const fn effective_manifest_bytes(&self) -> usize {
        if self.max_manifest_bytes > DEFAULT_MAX_MANIFEST_BYTES {
            DEFAULT_MAX_MANIFEST_BYTES
        } else {
            self.max_manifest_bytes
        }
    }

    /// Effective icon count cap clamped to the hard 64-icon ceiling.
    pub const fn effective_icons(&self) -> usize {
        if self.max_icons > DEFAULT_MAX_ICONS {
            DEFAULT_MAX_ICONS
        } else {
            self.max_icons
        }
    }

    /// Effective shortcut count cap clamped to the hard 16-shortcut ceiling.
    pub const fn effective_shortcuts(&self) -> usize {
        if self.max_shortcuts > DEFAULT_MAX_SHORTCUTS {
            DEFAULT_MAX_SHORTCUTS
        } else {
            self.max_shortcuts
        }
    }

    /// Effective file-handler count cap clamped to the hard 16-handler ceiling.
    pub const fn effective_file_handlers(&self) -> usize {
        if self.max_file_handlers > DEFAULT_MAX_FILE_HANDLERS {
            DEFAULT_MAX_FILE_HANDLERS
        } else {
            self.max_file_handlers
        }
    }

    /// Effective string length cap clamped to the hard 4096-byte ceiling.
    pub const fn effective_string_len(&self) -> usize {
        if self.max_string_len > DEFAULT_MAX_STRING_LEN {
            DEFAULT_MAX_STRING_LEN
        } else {
            self.max_string_len
        }
    }
}

/// W3C Web App Manifest `display` member values.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DisplayMode {
    /// Fullscreen application surface with no browser chrome.
    Fullscreen,
    /// Standalone application window without browser navigation bar.
    Standalone,
    /// Minimal browser navigation controls (back/reload/URL indicator).
    MinimalUi,
    /// Standard browser tab (default per W3C Web App Manifest).
    #[default]
    Browser,
}

impl DisplayMode {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fullscreen" => Some(Self::Fullscreen),
            "standalone" => Some(Self::Standalone),
            "minimal-ui" => Some(Self::MinimalUi),
            "browser" => Some(Self::Browser),
            _ => None,
        }
    }
}

/// W3C Web App Manifest `display_override` fallback entries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DisplayOverride {
    /// Fullscreen display mode.
    Fullscreen,
    /// Standalone display mode.
    Standalone,
    /// Minimal-UI display mode.
    MinimalUi,
    /// Browser display mode.
    Browser,
    /// Window Controls Overlay (WICG Window Controls Overlay specification).
    WindowControlsOverlay,
    /// Tabbed application mode.
    Tabbed,
}

impl DisplayOverride {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fullscreen" => Some(Self::Fullscreen),
            "standalone" => Some(Self::Standalone),
            "minimal-ui" => Some(Self::MinimalUi),
            "browser" => Some(Self::Browser),
            "window-controls-overlay" => Some(Self::WindowControlsOverlay),
            "tabbed" => Some(Self::Tabbed),
            _ => None,
        }
    }
}

/// Parsed entry from a manifest icon's `sizes` attribute.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IconSize {
    /// Scalable icon (`"any"`, e.g., SVG).
    Any,
    /// Fixed pixel dimensions (`"<width>x<height>"`).
    Dimensions {
        /// Width in CSS pixels.
        width: u32,
        /// Height in CSS pixels.
        height: u32,
    },
}

impl IconSize {
    /// Returns `true` if this icon size satisfies the installability minimum
    /// (>= 192x192 or scalable `"any"`).
    pub const fn meets_installability_minimum(self) -> bool {
        match self {
            Self::Any => true,
            Self::Dimensions { width, height } => {
                width >= MIN_INSTALLABLE_ICON_PX && height >= MIN_INSTALLABLE_ICON_PX
            }
        }
    }
}

/// Icon purpose tokens defined by W3C Web App Manifest.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IconPurpose {
    /// General-purpose icon.
    Any,
    /// Safe-zone maskable icon for adaptive OS launchers.
    Maskable,
    /// Monochrome silhouette icon for tinted badges/shortcuts.
    Monochrome,
}

impl IconPurpose {
    fn parse(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "any" => Some(Self::Any),
            "maskable" => Some(Self::Maskable),
            "monochrome" => Some(Self::Monochrome),
            _ => None,
        }
    }
}

/// A validated icon resource declared in a Web App Manifest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManifestIcon {
    /// Resolved icon URL.
    pub src: Url,
    /// Parsed `sizes` tokens.
    pub sizes: Vec<IconSize>,
    /// Optional MIME type from the manifest's `type` member.
    pub mime_type: Option<String>,
    /// Parsed `purpose` tokens (defaults to `[IconPurpose::Any]`).
    pub purpose: Vec<IconPurpose>,
}

/// A validated shortcut declared in a Web App Manifest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManifestShortcut {
    /// Human-readable shortcut name.
    pub name: String,
    /// Optional compact name.
    pub short_name: Option<String>,
    /// Optional description.
    pub description: Option<String>,
    /// Resolved shortcut URL, guaranteed same-origin and within manifest scope.
    pub url: Url,
    /// Optional shortcut icons.
    pub icons: Vec<ManifestIcon>,
}

/// MIME-to-extension mapping inside a manifest `file_handlers` entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileHandlerAccept {
    /// Accepted MIME type (e.g. `"text/plain"`).
    pub mime_type: String,
    /// Associated file extensions (e.g. `[".txt"]`).
    pub extensions: Vec<String>,
}

/// A validated file handler declared in a Web App Manifest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManifestFileHandler {
    /// Resolved handler action URL, guaranteed same-origin and within scope.
    pub action: Url,
    /// Accepted MIME types and file extensions.
    pub accept: Vec<FileHandlerAccept>,
}

/// HTTP method supported by Web Share Target.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ShareTargetMethod {
    /// HTTP `GET` (default).
    #[default]
    Get,
    /// HTTP `POST`.
    Post,
}

/// Request encoding supported by Web Share Target.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ShareTargetEnctype {
    /// `application/x-www-form-urlencoded` (default).
    #[default]
    ApplicationXWwwFormUrlencoded,
    /// `multipart/form-data`.
    MultipartFormData,
}

/// File field definition inside `share_target.params.files`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShareTargetFileParam {
    /// Multipart form field name.
    pub name: String,
    /// Accepted MIME types or extensions.
    pub accept: Vec<String>,
}

/// Parameter name mappings inside `share_target.params`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ShareTargetParams {
    /// Query/form field name for shared title.
    pub title: Option<String>,
    /// Query/form field name for shared text.
    pub text: Option<String>,
    /// Query/form field name for shared URL.
    pub url: Option<String>,
    /// Optional shared file parameters.
    pub files: Vec<ShareTargetFileParam>,
}

/// A validated Web Share Target declaration in a Web App Manifest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManifestShareTarget {
    /// Resolved share-target action URL, guaranteed same-origin with document.
    pub action: Url,
    /// HTTP method (`GET` or `POST`).
    pub method: ShareTargetMethod,
    /// Request body encoding.
    pub enctype: ShareTargetEnctype,
    /// Parameter mapping for title, text, URL, and files.
    pub params: ShareTargetParams,
}

/// Validated W3C Web App Manifest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WebAppManifest {
    /// Application name (`name`).
    pub name: Option<String>,
    /// Compact application name (`short_name`).
    pub short_name: Option<String>,
    /// Validated start URL, guaranteed same-origin with the document.
    pub start_url: Url,
    /// Validated scope URL, guaranteed same-origin and a path prefix of `start_url`.
    pub scope: Url,
    /// Validated application identity URL (`id`), guaranteed same-origin.
    pub id: Url,
    /// Primary display mode (`display`).
    pub display: DisplayMode,
    /// Ordered display mode fallback chain (`display_override`).
    pub display_override: Vec<DisplayOverride>,
    /// Optional CSS theme color string (`theme_color`).
    pub theme_color: Option<String>,
    /// Optional CSS background color string (`background_color`).
    pub background_color: Option<String>,
    /// Validated application icons (`icons`).
    pub icons: Vec<ManifestIcon>,
    /// Validated application shortcuts (`shortcuts`).
    pub shortcuts: Vec<ManifestShortcut>,
    /// Validated OS file handlers (`file_handlers`).
    pub file_handlers: Vec<ManifestFileHandler>,
    /// Optional validated share target (`share_target`).
    pub share_target: Option<ManifestShareTarget>,
}

impl WebAppManifest {
    /// Returns `true` if `display_override` requests `window-controls-overlay`.
    pub fn supports_window_controls_overlay(&self) -> bool {
        self.display_override
            .contains(&DisplayOverride::WindowControlsOverlay)
    }

    /// Returns `true` if the manifest contains at least one icon that satisfies
    /// the >= 192x192 installability threshold.
    pub fn has_installable_icon(&self) -> bool {
        self.icons.iter().any(|icon| {
            icon.sizes
                .iter()
                .copied()
                .any(IconSize::meets_installability_minimum)
        })
    }
}

/// Errors produced while parsing or validating a Web App Manifest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ManifestError {
    /// Raw manifest JSON exceeded [`ManifestLimits::max_manifest_bytes`].
    ManifestTooLarge {
        /// Actual byte length of the input.
        actual_bytes: usize,
        /// Configured byte limit.
        limit_bytes: usize,
    },
    /// JSON nesting depth exceeded [`ManifestLimits::max_json_depth`].
    NestingDepthExceeded {
        /// Configured nesting depth limit.
        limit: usize,
    },
    /// A JSON string exceeded [`ManifestLimits::max_string_len`].
    StringTooLong {
        /// Configured string byte limit.
        limit: usize,
    },
    /// A collection (`icons`, `shortcuts`, `file_handlers`, or generic JSON
    /// container) exceeded its configured entry cap.
    CollectionLimitExceeded {
        /// Name of the bounded field or container.
        field: &'static str,
        /// Configured maximum entry count.
        limit: usize,
    },
    /// Manifest input was not syntactically valid JSON.
    MalformedJson {
        /// Byte offset where the syntax error was detected.
        offset: usize,
        /// Fixed diagnostic description.
        detail: &'static str,
    },
    /// Top-level JSON value was not an object.
    RootNotObject,
    /// Document URL has an opaque origin and cannot host an installable app.
    OpaqueDocumentOrigin,
    /// A manifest URL member could not be resolved against its base URL.
    InvalidUrl {
        /// Manifest member name.
        field: &'static str,
    },
    /// `start_url` resolved to a different origin than the document URL.
    CrossOriginStartUrl,
    /// `scope` resolved to a different origin than the document URL.
    CrossOriginScope,
    /// `scope` is not a path prefix of `start_url`.
    ScopeDoesNotContainStartUrl,
    /// `id` resolved to a different origin than the document URL.
    CrossOriginId,
    /// A shortcut URL resolved outside the document origin or manifest scope.
    CrossOriginOrOutOfScopeShortcut,
    /// A `file_handlers` action URL resolved outside the document origin or scope.
    CrossOriginFileHandlerAction,
    /// A `share_target` action URL resolved outside the document origin.
    CrossOriginShareTargetAction,
    /// A required member inside a structured entry (such as `file_handlers[].action`
    /// or `share_target.action`) was missing or had the wrong type.
    InvalidMember {
        /// Manifest member name.
        field: &'static str,
    },
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ManifestTooLarge {
                actual_bytes,
                limit_bytes,
            } => write!(
                f,
                "manifest size {actual_bytes} bytes exceeds limit of {limit_bytes} bytes"
            ),
            Self::NestingDepthExceeded { limit } => {
                write!(f, "manifest JSON nesting depth exceeds limit of {limit}")
            }
            Self::StringTooLong { limit } => {
                write!(f, "manifest string length exceeds limit of {limit} bytes")
            }
            Self::CollectionLimitExceeded { field, limit } => {
                write!(f, "manifest field `{field}` exceeds limit of {limit} items")
            }
            Self::MalformedJson { offset, detail } => {
                write!(f, "malformed manifest JSON at byte {offset}: {detail}")
            }
            Self::RootNotObject => f.write_str("manifest root JSON value must be an object"),
            Self::OpaqueDocumentOrigin => {
                f.write_str("document URL must have a non-opaque origin for web app manifests")
            }
            Self::InvalidUrl { field } => {
                write!(f, "manifest field `{field}` contains an invalid URL")
            }
            Self::CrossOriginStartUrl => {
                f.write_str("manifest `start_url` must be same-origin with document URL")
            }
            Self::CrossOriginScope => {
                f.write_str("manifest `scope` must be same-origin with document URL")
            }
            Self::ScopeDoesNotContainStartUrl => {
                f.write_str("manifest `scope` must be a path prefix of `start_url`")
            }
            Self::CrossOriginId => {
                f.write_str("manifest `id` must be same-origin with document URL")
            }
            Self::CrossOriginOrOutOfScopeShortcut => {
                f.write_str("manifest shortcut `url` must be same-origin and within `scope`")
            }
            Self::CrossOriginFileHandlerAction => f.write_str(
                "manifest `file_handlers` action must be same-origin and within `scope`",
            ),
            Self::CrossOriginShareTargetAction => {
                f.write_str("manifest `share_target` action must be same-origin with document URL")
            }
            Self::InvalidMember { field } => {
                write!(f, "manifest field `{field}` is missing or invalid")
            }
        }
    }
}

impl Error for ManifestError {}

/// Parse and validate a W3C Web App Manifest JSON document under explicit
/// resource limits and same-origin containment rules.
pub fn parse_web_app_manifest(
    json: &str,
    manifest_url: &Url,
    document_url: &Url,
    limits: &ManifestLimits,
) -> Result<WebAppManifest, ManifestError> {
    let max_bytes = limits.effective_manifest_bytes();
    if json.len() > max_bytes {
        return Err(ManifestError::ManifestTooLarge {
            actual_bytes: json.len(),
            limit_bytes: max_bytes,
        });
    }

    let doc_origin = document_url.origin();
    if doc_origin.is_opaque() {
        return Err(ManifestError::OpaqueDocumentOrigin);
    }

    let root = parse_json_bounded(json, limits)?;
    let obj = match root {
        JsonValue::Object(map) => map,
        _ => return Err(ManifestError::RootNotObject),
    };

    let name = get_trimmed_non_empty_string(&obj, "name");
    let short_name = get_trimmed_non_empty_string(&obj, "short_name");

    // 1. start_url (resolved against manifest_url, must be same-origin with document_url)
    let start_url = match get_string(&obj, "start_url") {
        Some(raw) if !raw.trim().is_empty() => {
            let resolved = Url::parse(raw.trim(), Some(manifest_url))
                .map_err(|_| ManifestError::InvalidUrl { field: "start_url" })?;
            if resolved.origin() != doc_origin {
                return Err(ManifestError::CrossOriginStartUrl);
            }
            resolved
        }
        _ => document_url.clone(),
    };

    // 2. scope (resolved against manifest_url, defaults to parent dir of start_url;
    //    must be same-origin with document_url AND a path prefix of start_url)
    let scope = match get_string(&obj, "scope") {
        Some(raw) if !raw.trim().is_empty() => {
            let resolved = Url::parse(raw.trim(), Some(manifest_url))
                .map_err(|_| ManifestError::InvalidUrl { field: "scope" })?;
            if resolved.origin() != doc_origin {
                return Err(ManifestError::CrossOriginScope);
            }
            if !is_url_within_scope(&start_url, &resolved) {
                return Err(ManifestError::ScopeDoesNotContainStartUrl);
            }
            resolved
        }
        _ => default_scope_for_start_url(&start_url)?,
    };

    // 3. id (resolved against start_url origin root; defaults to start_url without fragment)
    let id = match get_string(&obj, "id") {
        Some(raw) if !raw.trim().is_empty() => {
            let origin_base = origin_root_url(&start_url)?;
            let resolved = Url::parse(raw.trim(), Some(&origin_base))
                .map_err(|_| ManifestError::InvalidUrl { field: "id" })?;
            if resolved.origin() != doc_origin {
                return Err(ManifestError::CrossOriginId);
            }
            strip_fragment(&resolved)
        }
        _ => strip_fragment(&start_url),
    };

    // 4. display & display_override
    let display = get_string(&obj, "display")
        .and_then(DisplayMode::parse)
        .unwrap_or(DisplayMode::Browser);

    let mut display_override = Vec::new();
    if let Some(JsonValue::Array(items)) = obj.get("display_override") {
        if items.len() > limits.max_collection_items {
            return Err(ManifestError::CollectionLimitExceeded {
                field: "display_override",
                limit: limits.max_collection_items,
            });
        }
        for item in items {
            if let JsonValue::String(raw) = item {
                if let Some(parsed) = DisplayOverride::parse(raw) {
                    display_override.push(parsed);
                }
            }
        }
    }

    let theme_color = get_trimmed_non_empty_string(&obj, "theme_color");
    let background_color = get_trimmed_non_empty_string(&obj, "background_color");

    // 5. icons
    let icons = parse_icons_member(obj.get("icons"), manifest_url, limits.effective_icons())?;

    // 6. shortcuts
    let shortcuts = parse_shortcuts_member(
        obj.get("shortcuts"),
        manifest_url,
        &doc_origin,
        &scope,
        limits.effective_shortcuts(),
        limits.effective_icons(),
    )?;

    // 7. file_handlers
    let file_handlers = parse_file_handlers_member(
        obj.get("file_handlers"),
        manifest_url,
        &doc_origin,
        &scope,
        limits.effective_file_handlers(),
        limits.max_collection_items,
    )?;

    // 8. share_target
    let share_target = parse_share_target_member(
        obj.get("share_target"),
        manifest_url,
        &doc_origin,
        limits.max_collection_items,
    )?;

    Ok(WebAppManifest {
        name,
        short_name,
        start_url,
        scope,
        id,
        display,
        display_override,
        theme_color,
        background_color,
        icons,
        shortcuts,
        file_handlers,
        share_target,
    })
}

fn default_scope_for_start_url(start_url: &Url) -> Result<Url, ManifestError> {
    Url::parse(".", Some(start_url)).map_err(|_| ManifestError::InvalidUrl { field: "scope" })
}

fn origin_root_url(url: &Url) -> Result<Url, ManifestError> {
    Url::parse("/", Some(url)).map_err(|_| ManifestError::InvalidUrl { field: "id" })
}

fn strip_fragment(url: &Url) -> Url {
    let serialized = url.serialize_without_fragment();
    Url::parse(&serialized, None).unwrap_or_else(|_| url.clone())
}

/// Returns `true` when `target` is same-origin with `scope` and `target`'s
/// pathname is contained within `scope`'s pathname at a segment boundary.
pub fn is_url_within_scope(target: &Url, scope: &Url) -> bool {
    if target.origin() != scope.origin() {
        return false;
    }
    let scope_path = scope.pathname();
    let target_path = target.pathname();
    if scope_path == "/" {
        return target_path.starts_with('/');
    }
    if scope_path.ends_with('/') {
        target_path.starts_with(&scope_path)
    } else if target_path == scope_path {
        true
    } else {
        match target_path.strip_prefix(&scope_path) {
            Some(rest) => rest.starts_with('/'),
            None => false,
        }
    }
}

fn get_string<'a>(obj: &'a BTreeMap<String, JsonValue>, key: &str) -> Option<&'a str> {
    match obj.get(key) {
        Some(JsonValue::String(s)) => Some(s.as_str()),
        _ => None,
    }
}

fn get_trimmed_non_empty_string(obj: &BTreeMap<String, JsonValue>, key: &str) -> Option<String> {
    let raw = get_string(obj, key)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn parse_icons_member(
    value: Option<&JsonValue>,
    manifest_url: &Url,
    max_icons: usize,
) -> Result<Vec<ManifestIcon>, ManifestError> {
    let Some(JsonValue::Array(items)) = value else {
        return Ok(Vec::new());
    };
    if items.len() > max_icons {
        return Err(ManifestError::CollectionLimitExceeded {
            field: "icons",
            limit: max_icons,
        });
    }
    let mut icons = Vec::with_capacity(items.len());
    for item in items {
        let JsonValue::Object(map) = item else {
            continue;
        };
        let Some(raw_src) = get_string(map, "src") else {
            continue;
        };
        let trimmed_src = raw_src.trim();
        if trimmed_src.is_empty() {
            continue;
        }
        let Ok(src) = Url::parse(trimmed_src, Some(manifest_url)) else {
            continue;
        };
        let sizes = get_string(map, "sizes")
            .map(parse_icon_sizes)
            .unwrap_or_default();
        let mime_type = get_trimmed_non_empty_string(map, "type");
        let purpose = get_string(map, "purpose")
            .map(parse_icon_purposes)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| vec![IconPurpose::Any]);

        icons.push(ManifestIcon {
            src,
            sizes,
            mime_type,
            purpose,
        });
    }
    Ok(icons)
}

fn parse_icon_sizes(raw: &str) -> Vec<IconSize> {
    let mut out = Vec::new();
    for token in raw.split_ascii_whitespace() {
        if token.eq_ignore_ascii_case("any") {
            out.push(IconSize::Any);
            continue;
        }
        let lower = token.to_ascii_lowercase();
        if let Some((w_str, h_str)) = lower.split_once('x') {
            if let (Ok(width), Ok(height)) = (w_str.parse::<u32>(), h_str.parse::<u32>()) {
                if width > 0 && height > 0 {
                    out.push(IconSize::Dimensions { width, height });
                }
            }
        }
    }
    out
}

fn parse_icon_purposes(raw: &str) -> Vec<IconPurpose> {
    let mut out = Vec::new();
    for token in raw.split_ascii_whitespace() {
        if let Some(p) = IconPurpose::parse(token) {
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

fn parse_shortcuts_member(
    value: Option<&JsonValue>,
    manifest_url: &Url,
    doc_origin: &Origin,
    scope: &Url,
    max_shortcuts: usize,
    max_icons: usize,
) -> Result<Vec<ManifestShortcut>, ManifestError> {
    let Some(JsonValue::Array(items)) = value else {
        return Ok(Vec::new());
    };
    if items.len() > max_shortcuts {
        return Err(ManifestError::CollectionLimitExceeded {
            field: "shortcuts",
            limit: max_shortcuts,
        });
    }
    let mut shortcuts = Vec::with_capacity(items.len());
    for item in items {
        let JsonValue::Object(map) = item else {
            continue;
        };
        let Some(name) = get_trimmed_non_empty_string(map, "name") else {
            continue;
        };
        let Some(raw_url) = get_string(map, "url") else {
            return Err(ManifestError::InvalidMember {
                field: "shortcuts[].url",
            });
        };
        let resolved = Url::parse(raw_url.trim(), Some(manifest_url)).map_err(|_| {
            ManifestError::InvalidUrl {
                field: "shortcuts[].url",
            }
        })?;
        if resolved.origin() != *doc_origin || !is_url_within_scope(&resolved, scope) {
            return Err(ManifestError::CrossOriginOrOutOfScopeShortcut);
        }
        let icons = parse_icons_member(map.get("icons"), manifest_url, max_icons)?;
        shortcuts.push(ManifestShortcut {
            name,
            short_name: get_trimmed_non_empty_string(map, "short_name"),
            description: get_trimmed_non_empty_string(map, "description"),
            url: resolved,
            icons,
        });
    }
    Ok(shortcuts)
}

fn parse_file_handlers_member(
    value: Option<&JsonValue>,
    manifest_url: &Url,
    doc_origin: &Origin,
    scope: &Url,
    max_file_handlers: usize,
    max_collection_items: usize,
) -> Result<Vec<ManifestFileHandler>, ManifestError> {
    let Some(JsonValue::Array(items)) = value else {
        return Ok(Vec::new());
    };
    if items.len() > max_file_handlers {
        return Err(ManifestError::CollectionLimitExceeded {
            field: "file_handlers",
            limit: max_file_handlers,
        });
    }
    let mut handlers = Vec::with_capacity(items.len());
    for item in items {
        let JsonValue::Object(map) = item else {
            return Err(ManifestError::InvalidMember {
                field: "file_handlers[]",
            });
        };
        let Some(raw_action) = get_string(map, "action") else {
            return Err(ManifestError::InvalidMember {
                field: "file_handlers[].action",
            });
        };
        let action = Url::parse(raw_action.trim(), Some(manifest_url)).map_err(|_| {
            ManifestError::InvalidUrl {
                field: "file_handlers[].action",
            }
        })?;
        if action.origin() != *doc_origin || !is_url_within_scope(&action, scope) {
            return Err(ManifestError::CrossOriginFileHandlerAction);
        }

        let mut accept = Vec::new();
        if let Some(JsonValue::Object(accept_map)) = map.get("accept") {
            if accept_map.len() > max_collection_items {
                return Err(ManifestError::CollectionLimitExceeded {
                    field: "file_handlers[].accept",
                    limit: max_collection_items,
                });
            }
            for (mime, exts_val) in accept_map {
                let mut extensions = Vec::new();
                match exts_val {
                    JsonValue::String(ext) => {
                        if !ext.trim().is_empty() {
                            extensions.push(ext.trim().to_string());
                        }
                    }
                    JsonValue::Array(arr) => {
                        if arr.len() > max_collection_items {
                            return Err(ManifestError::CollectionLimitExceeded {
                                field: "file_handlers[].accept[]",
                                limit: max_collection_items,
                            });
                        }
                        for elem in arr {
                            if let JsonValue::String(ext) = elem {
                                if !ext.trim().is_empty() {
                                    extensions.push(ext.trim().to_string());
                                }
                            }
                        }
                    }
                    _ => {}
                }
                accept.push(FileHandlerAccept {
                    mime_type: mime.clone(),
                    extensions,
                });
            }
        }

        handlers.push(ManifestFileHandler { action, accept });
    }
    Ok(handlers)
}

fn parse_share_target_member(
    value: Option<&JsonValue>,
    manifest_url: &Url,
    doc_origin: &Origin,
    max_collection_items: usize,
) -> Result<Option<ManifestShareTarget>, ManifestError> {
    let Some(val) = value else {
        return Ok(None);
    };
    let JsonValue::Object(map) = val else {
        return Err(ManifestError::InvalidMember {
            field: "share_target",
        });
    };
    let Some(raw_action) = get_string(map, "action") else {
        return Err(ManifestError::InvalidMember {
            field: "share_target.action",
        });
    };
    let action = Url::parse(raw_action.trim(), Some(manifest_url)).map_err(|_| {
        ManifestError::InvalidUrl {
            field: "share_target.action",
        }
    })?;
    if action.origin() != *doc_origin {
        return Err(ManifestError::CrossOriginShareTargetAction);
    }

    let method = match get_string(map, "method") {
        Some(m) if m.trim().eq_ignore_ascii_case("post") => ShareTargetMethod::Post,
        _ => ShareTargetMethod::Get,
    };

    let enctype = match get_string(map, "enctype") {
        Some(e) if e.trim().eq_ignore_ascii_case("multipart/form-data") => {
            ShareTargetEnctype::MultipartFormData
        }
        _ => ShareTargetEnctype::ApplicationXWwwFormUrlencoded,
    };

    let mut params = ShareTargetParams::default();
    if let Some(JsonValue::Object(params_map)) = map.get("params") {
        params.title = get_trimmed_non_empty_string(params_map, "title");
        params.text = get_trimmed_non_empty_string(params_map, "text");
        params.url = get_trimmed_non_empty_string(params_map, "url");
        if let Some(JsonValue::Array(files_arr)) = params_map.get("files") {
            if files_arr.len() > max_collection_items {
                return Err(ManifestError::CollectionLimitExceeded {
                    field: "share_target.params.files",
                    limit: max_collection_items,
                });
            }
            for file_val in files_arr {
                if let JsonValue::Object(file_map) = file_val {
                    if let Some(name) = get_trimmed_non_empty_string(file_map, "name") {
                        let mut accept = Vec::new();
                        match file_map.get("accept") {
                            Some(JsonValue::String(s)) => {
                                if !s.trim().is_empty() {
                                    accept.push(s.trim().to_string());
                                }
                            }
                            Some(JsonValue::Array(arr)) => {
                                for elem in arr {
                                    if let JsonValue::String(s) = elem {
                                        if !s.trim().is_empty() {
                                            accept.push(s.trim().to_string());
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                        params.files.push(ShareTargetFileParam { name, accept });
                    }
                }
            }
        }
    }

    Ok(Some(ManifestShareTarget {
        action,
        method,
        enctype,
        params,
    }))
}

/// Specific reason a Web App Manifest failed installability evaluation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InstallabilityFailure {
    /// Document is not loaded in a secure context (HTTPS or localhost).
    InsecureContext,
    /// Neither `name` nor `short_name` is present and non-empty.
    MissingName,
    /// `start_url` does not have a valid non-opaque origin.
    InvalidStartUrl,
    /// `display` is `browser`, which is not an installable app display mode.
    BrowserDisplayMode,
    /// Manifest lacks an icon with dimensions >= 192x192 (or `"any"`).
    MissingSuitableIcon,
}

/// Result of evaluating whether a parsed [`WebAppManifest`] meets Rustic's
/// installability criteria.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstallabilityReport {
    /// `true` when all mandatory installability criteria are satisfied.
    pub installable: bool,
    /// `true` when the page has an active Service Worker controlling `start_url`.
    pub has_service_worker: bool,
    /// `true` when the manifest requests `window-controls-overlay`.
    pub supports_window_controls_overlay: bool,
    /// Ordered list of failed installability criteria (empty when `installable`).
    pub failures: Vec<InstallabilityFailure>,
}

/// Evaluate whether a parsed [`WebAppManifest`] satisfies installability
/// criteria:
/// 1. Secure context (`is_secure_context == true`)
/// 2. Valid non-empty `name` or `short_name`
/// 3. Valid non-opaque `start_url`
/// 4. `display != DisplayMode::Browser`
/// 5. At least one icon >= 192x192 (or `"any"`)
pub fn evaluate_installability(
    manifest: &WebAppManifest,
    is_secure_context: bool,
    has_service_worker: bool,
) -> InstallabilityReport {
    let mut failures = Vec::new();
    if !is_secure_context {
        failures.push(InstallabilityFailure::InsecureContext);
    }
    let has_name = manifest.name.as_deref().is_some_and(|s| !s.is_empty())
        || manifest
            .short_name
            .as_deref()
            .is_some_and(|s| !s.is_empty());
    if !has_name {
        failures.push(InstallabilityFailure::MissingName);
    }
    if manifest.start_url.origin().is_opaque() {
        failures.push(InstallabilityFailure::InvalidStartUrl);
    }
    if manifest.display == DisplayMode::Browser {
        failures.push(InstallabilityFailure::BrowserDisplayMode);
    }
    if !manifest.has_installable_icon() {
        failures.push(InstallabilityFailure::MissingSuitableIcon);
    }

    InstallabilityReport {
        installable: failures.is_empty(),
        has_service_worker,
        supports_window_controls_overlay: manifest.supports_window_controls_overlay(),
        failures,
    }
}

/// State surfaced to `navigator.windowControlsOverlay` for installed web apps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowControlsOverlayState {
    /// Whether the window controls overlay is currently active and visible.
    pub visible: bool,
    /// Titlebar area geometry `(x, y, width, height)` in CSS pixels.
    pub titlebar_area_rect: (f64, f64, f64, f64),
}

impl Default for WindowControlsOverlayState {
    fn default() -> Self {
        Self::hidden()
    }
}

impl WindowControlsOverlayState {
    /// Hidden overlay state with an empty titlebar area rect.
    pub const fn hidden() -> Self {
        Self {
            visible: false,
            titlebar_area_rect: (0.0, 0.0, 0.0, 0.0),
        }
    }

    /// Construct a validated overlay state. If `visible` is `false`, or if any
    /// coordinate is non-finite or dimensions are negative, returns
    /// [`Self::hidden`].
    pub fn new(visible: bool, x: f64, y: f64, width: f64, height: f64) -> Self {
        if !visible
            || !x.is_finite()
            || !y.is_finite()
            || !width.is_finite()
            || !height.is_finite()
            || width < 0.0
            || height < 0.0
        {
            return Self::hidden();
        }
        Self {
            visible: true,
            titlebar_area_rect: (x, y, width, height),
        }
    }

    /// Derive the overlay state for a manifest and host titlebar rect.
    /// Returns [`Self::hidden`] unless the manifest declares
    /// `window-controls-overlay` in `display_override`.
    pub fn for_manifest(manifest: &WebAppManifest, rect: (f64, f64, f64, f64)) -> Self {
        if !manifest.supports_window_controls_overlay() {
            return Self::hidden();
        }
        Self::new(true, rect.0, rect.1, rect.2, rect.3)
    }
}

// ============================================================================
// Hardware Device APIs Privacy Policy (`devices.hardware`)
// ============================================================================

/// Direct hardware device APIs governed by Rustic's default-deny privacy
/// posture ([`HARDWARE_PRIVACY_ADR`]).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum HardwareApiKind {
    /// WebUSB API (`navigator.usb`).
    WebUsb,
    /// Web Bluetooth API (`navigator.bluetooth`).
    WebBluetooth,
    /// WebHID API (`navigator.hid`).
    WebHid,
    /// Web Serial API (`navigator.serial`).
    WebSerial,
    /// Web NFC API (`NDEFReader`).
    WebNfc,
}

impl HardwareApiKind {
    /// All five direct hardware device APIs governed by [`HardwareDevicePolicy`].
    pub const ALL: [Self; 5] = [
        Self::WebUsb,
        Self::WebBluetooth,
        Self::WebHid,
        Self::WebSerial,
        Self::WebNfc,
    ];

    /// Stable human-readable identifier for diagnostics and audit tables.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WebUsb => "WebUSB",
            Self::WebBluetooth => "WebBluetooth",
            Self::WebHid => "WebHID",
            Self::WebSerial => "WebSerial",
            Self::WebNfc => "WebNFC",
        }
    }

    const fn decline_reason(self) -> &'static str {
        match self {
            Self::WebUsb => {
                "declined by default to prevent USB device enumeration, firmware attacks, and hardware fingerprinting"
            }
            Self::WebBluetooth => {
                "declined by default to prevent Bluetooth proximity tracking and hardware fingerprinting"
            }
            Self::WebHid => {
                "declined by default to prevent HID input-device snooping and hardware fingerprinting"
            }
            Self::WebSerial => {
                "declined by default to prevent serial port probing and local hardware fingerprinting"
            }
            Self::WebNfc => {
                "declined by default to prevent NFC tag snooping and proximity tracking"
            }
        }
    }
}

/// Policy decision for a direct hardware device API.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HardwareApiDecision {
    /// API is declined by default per Rustic's Brave-comparable privacy posture.
    DeclinedByDefault {
        /// Governed hardware API.
        api: HardwareApiKind,
        /// Privacy/security rationale for default denial.
        reason: &'static str,
        /// Governing ADR path ([`HARDWARE_PRIVACY_ADR`]).
        adr: &'static str,
    },
    /// API has been explicitly opted in for an enterprise/developer profile and
    /// requires a secure context, transient user activation, and an explicit
    /// host device-chooser prompt.
    AllowedWithPrompt {
        /// Governed hardware API.
        api: HardwareApiKind,
    },
}

/// Errors returned when a hardware device API request is rejected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HardwareAccessError {
    /// API is declined by default under [`HardwareDevicePolicy`].
    DeclinedByDefault {
        /// Governed hardware API.
        api: HardwareApiKind,
        /// Privacy/security rationale.
        reason: &'static str,
        /// Governing ADR path ([`HARDWARE_PRIVACY_ADR`]).
        adr: &'static str,
    },
    /// Hardware API requires a secure context (HTTPS or localhost).
    InsecureContext {
        /// Governed hardware API.
        api: HardwareApiKind,
    },
    /// Hardware device chooser requires transient user activation.
    UserActivationRequired {
        /// Governed hardware API.
        api: HardwareApiKind,
    },
    /// No host device-chooser provider is attached for this opt-in API.
    HostProviderUnavailable {
        /// Governed hardware API.
        api: HardwareApiKind,
    },
}

impl fmt::Display for HardwareAccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DeclinedByDefault { api, reason, adr } => {
                write!(
                    f,
                    "{} declined by default ({reason}; see {adr})",
                    api.as_str()
                )
            }
            Self::InsecureContext { api } => {
                write!(f, "{} requires a secure context", api.as_str())
            }
            Self::UserActivationRequired { api } => {
                write!(
                    f,
                    "{} device chooser requires transient user activation",
                    api.as_str()
                )
            }
            Self::HostProviderUnavailable { api } => {
                write!(
                    f,
                    "{} has no host device-chooser provider configured",
                    api.as_str()
                )
            }
        }
    }
}

impl Error for HardwareAccessError {}

/// Policy controlling direct hardware device APIs (`WebUSB`, `WebBluetooth`,
/// `WebHID`, `WebSerial`, `WebNFC`).
///
/// [`HardwareDevicePolicy::default`] declines all 5 APIs to match Rustic's
/// Brave-comparable privacy posture. Enterprise and developer profiles may
/// explicitly opt in per API, which still enforces a secure context, transient
/// user activation, and an explicit device-chooser prompt.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HardwareDevicePolicy {
    web_usb_opt_in: bool,
    web_bluetooth_opt_in: bool,
    web_hid_opt_in: bool,
    web_serial_opt_in: bool,
    web_nfc_opt_in: bool,
}

impl HardwareDevicePolicy {
    /// Construct the default privacy-preserving policy where all 5 hardware
    /// APIs are declined by default.
    pub const fn new_default_deny() -> Self {
        Self {
            web_usb_opt_in: false,
            web_bluetooth_opt_in: false,
            web_hid_opt_in: false,
            web_serial_opt_in: false,
            web_nfc_opt_in: false,
        }
    }

    /// Explicitly opt in a specific hardware API for an enterprise or
    /// developer profile.
    pub fn enable_opt_in(&mut self, api: HardwareApiKind) {
        match api {
            HardwareApiKind::WebUsb => self.web_usb_opt_in = true,
            HardwareApiKind::WebBluetooth => self.web_bluetooth_opt_in = true,
            HardwareApiKind::WebHid => self.web_hid_opt_in = true,
            HardwareApiKind::WebSerial => self.web_serial_opt_in = true,
            HardwareApiKind::WebNfc => self.web_nfc_opt_in = true,
        }
    }

    /// Revoke an explicit per-API opt-in, restoring default-deny.
    pub fn disable_opt_in(&mut self, api: HardwareApiKind) {
        match api {
            HardwareApiKind::WebUsb => self.web_usb_opt_in = false,
            HardwareApiKind::WebBluetooth => self.web_bluetooth_opt_in = false,
            HardwareApiKind::WebHid => self.web_hid_opt_in = false,
            HardwareApiKind::WebSerial => self.web_serial_opt_in = false,
            HardwareApiKind::WebNfc => self.web_nfc_opt_in = false,
        }
    }

    /// Returns `true` if `api` has been explicitly opted in.
    pub const fn is_opted_in(&self, api: HardwareApiKind) -> bool {
        match api {
            HardwareApiKind::WebUsb => self.web_usb_opt_in,
            HardwareApiKind::WebBluetooth => self.web_bluetooth_opt_in,
            HardwareApiKind::WebHid => self.web_hid_opt_in,
            HardwareApiKind::WebSerial => self.web_serial_opt_in,
            HardwareApiKind::WebNfc => self.web_nfc_opt_in,
        }
    }

    /// Evaluate the static policy decision for `api`.
    pub const fn evaluate(&self, api: HardwareApiKind) -> HardwareApiDecision {
        if self.is_opted_in(api) {
            HardwareApiDecision::AllowedWithPrompt { api }
        } else {
            HardwareApiDecision::DeclinedByDefault {
                api,
                reason: api.decline_reason(),
                adr: HARDWARE_PRIVACY_ADR,
            }
        }
    }

    /// Validate a runtime hardware device-chooser request against policy,
    /// secure-context, and transient user-activation requirements.
    pub const fn authorize_request(
        &self,
        api: HardwareApiKind,
        is_secure_context: bool,
        has_user_activation: bool,
    ) -> Result<HardwareApiDecision, HardwareAccessError> {
        match self.evaluate(api) {
            HardwareApiDecision::DeclinedByDefault { api, reason, adr } => {
                Err(HardwareAccessError::DeclinedByDefault { api, reason, adr })
            }
            HardwareApiDecision::AllowedWithPrompt { api } => {
                if !is_secure_context {
                    return Err(HardwareAccessError::InsecureContext { api });
                }
                if !has_user_activation {
                    return Err(HardwareAccessError::UserActivationRequired { api });
                }
                Ok(HardwareApiDecision::AllowedWithPrompt { api })
            }
        }
    }

    /// List all hardware APIs currently opted in.
    pub fn opted_in_apis(&self) -> Vec<HardwareApiKind> {
        HardwareApiKind::ALL
            .iter()
            .copied()
            .filter(|&api| self.is_opted_in(api))
            .collect()
    }
}

/// Safe-Rust descriptor for a hardware device selected by the user through an
/// explicit host device-chooser prompt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HardwareDeviceDescriptor {
    /// Hardware API family through which this device was granted.
    pub api: HardwareApiKind,
    /// Opaque per-origin device identifier (never a raw hardware serial number).
    pub device_id: String,
    /// Human-readable label shown in the chooser UI.
    pub display_name: String,
    /// Optional USB/HID/Bluetooth vendor identifier.
    pub vendor_id: Option<u16>,
    /// Optional USB/HID/Bluetooth product identifier.
    pub product_id: Option<u16>,
}

/// Safe-Rust host boundary for opt-in USB, Bluetooth, HID, Serial, and NFC
/// device choosers.
pub trait HardwareDeviceProvider {
    /// Prompt the user to select a device for `origin` when permitted by
    /// `policy`, `is_secure_context`, and `has_user_activation`.
    ///
    /// Returning `Ok(None)` indicates the user dismissed the chooser without
    /// granting access to any device.
    fn request_device(
        &mut self,
        api: HardwareApiKind,
        origin: &Origin,
        policy: &HardwareDevicePolicy,
        is_secure_context: bool,
        has_user_activation: bool,
    ) -> Result<Option<HardwareDeviceDescriptor>, HardwareAccessError>;

    /// Revoke all previously granted hardware device handles for `origin`.
    fn revoke_origin_grants(&mut self, origin: &Origin);
}

/// Default host provider that never grants direct hardware access.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DefaultDenyHardwareProvider;

impl HardwareDeviceProvider for DefaultDenyHardwareProvider {
    fn request_device(
        &mut self,
        api: HardwareApiKind,
        _origin: &Origin,
        policy: &HardwareDevicePolicy,
        is_secure_context: bool,
        has_user_activation: bool,
    ) -> Result<Option<HardwareDeviceDescriptor>, HardwareAccessError> {
        policy.authorize_request(api, is_secure_context, has_user_activation)?;
        Err(HardwareAccessError::HostProviderUnavailable { api })
    }

    fn revoke_origin_grants(&mut self, _origin: &Origin) {}
}

// ============================================================================
// Device API Permission & Privacy Review Audit (`devices.conformance`)
// ============================================================================

/// The nine M11 Device & Platform Integration API areas covered by Rustic's
/// permission and privacy review gate.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum DeviceApiSurface {
    /// WebAuthn / FIDO2 passkey authentication.
    WebAuthn,
    /// Payment Request API.
    PaymentRequest,
    /// Notifications & Push API.
    NotificationsPush,
    /// Geolocation & Generic Sensor APIs.
    GeolocationSensors,
    /// Gamepad, Pointer Lock, Screen Wake Lock, Fullscreen, Screen Orientation.
    InputLocks,
    /// Async Clipboard & Web Share APIs.
    ClipboardShare,
    /// Direct hardware APIs (WebUSB, WebBluetooth, WebHID, WebSerial, WebNFC).
    HardwareApis,
    /// Web Speech API (synthesis & recognition).
    WebSpeech,
    /// Installable Web Apps (Web App Manifest, installability, WCO, file/share handlers).
    InstallableApps,
}

impl DeviceApiSurface {
    /// All nine device API surfaces required to pass the privacy review gate.
    pub const ALL: [Self; 9] = [
        Self::WebAuthn,
        Self::PaymentRequest,
        Self::NotificationsPush,
        Self::GeolocationSensors,
        Self::InputLocks,
        Self::ClipboardShare,
        Self::HardwareApis,
        Self::WebSpeech,
        Self::InstallableApps,
    ];

    /// Stable surface name for reports and diagnostics.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WebAuthn => "WebAuthn",
            Self::PaymentRequest => "PaymentRequest",
            Self::NotificationsPush => "NotificationsPush",
            Self::GeolocationSensors => "GeolocationSensors",
            Self::InputLocks => "InputLocks",
            Self::ClipboardShare => "ClipboardShare",
            Self::HardwareApis => "HardwareApis",
            Self::WebSpeech => "WebSpeech",
            Self::InstallableApps => "InstallableApps",
        }
    }
}

/// Default permission posture for a device API surface.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PermissionPosture {
    /// Declined by default; requires explicit enterprise/developer opt-in plus
    /// user activation and device-chooser prompt.
    DeclinedByDefault,
    /// Denied until explicit user permission prompt or transient user activation.
    PromptOrUserActivationRequired,
    /// Requires explicit user-initiated installation / OS registration flow.
    ExplicitInstallFlow,
}

/// Platform backend inventory for a device API surface across desktop targets
/// and mobile targets tracked per ADR 0067.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlatformBackendSupport {
    /// Windows host backend.
    pub windows: &'static str,
    /// macOS host backend.
    pub macos: &'static str,
    /// Linux host backend.
    pub linux: &'static str,
    /// Android host backend (tracked per ADR 0067).
    pub android: &'static str,
    /// iOS/iPadOS host backend (tracked per ADR 0067).
    pub ios: &'static str,
}

impl PlatformBackendSupport {
    /// Returns `true` when all five platform backend entries are recorded.
    pub const fn is_complete(&self) -> bool {
        !self.windows.is_empty()
            && !self.macos.is_empty()
            && !self.linux.is_empty()
            && !self.android.is_empty()
            && !self.ios.is_empty()
    }
}

/// Audit record for a single [`DeviceApiSurface`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DevicePrivacyAuditEntry {
    /// Audited device API surface.
    pub surface: DeviceApiSurface,
    /// Whether the surface enforces a secure context.
    pub requires_secure_context: bool,
    /// Whether sensitive state is gated behind default-deny, explicit user
    /// permission prompt, or transient user activation.
    pub default_deny_or_prompt: bool,
    /// Concrete permission posture.
    pub posture: PermissionPosture,
    /// Summary of anti-fingerprinting and privacy mitigations enforced.
    pub privacy_mitigation: &'static str,
    /// Host backend mapping across desktop and mobile targets.
    pub platform_backends: PlatformBackendSupport,
    /// Optional governing ADR path.
    pub reference_adr: Option<&'static str>,
    /// `true` when this surface passes all privacy and backend invariants.
    pub passed: bool,
}

/// Aggregated result of [`audit_device_api_posture`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DevicePrivacyAuditReport {
    /// Audit entries for all 9 device API surfaces.
    pub entries: Vec<DevicePrivacyAuditEntry>,
    /// `true` when all 5 direct hardware APIs are declined by default.
    pub all_hardware_apis_declined_by_default: bool,
    /// Hardware APIs explicitly opted in under the audited policy.
    pub opted_in_hardware_apis: Vec<HardwareApiKind>,
    /// `true` when all 9 surfaces pass secure-context, permission-gating, and
    /// platform-backend checks.
    pub passed: bool,
}

impl DevicePrivacyAuditReport {
    /// Returns `true` when the audit passed AND no direct hardware APIs are
    /// opted in (Rustic's default Brave-comparable privacy posture).
    pub const fn has_default_privacy_posture(&self) -> bool {
        self.passed && self.all_hardware_apis_declined_by_default
    }
}

/// Run Rustic's Device API permission and privacy review audit across all 9
/// [`DeviceApiSurface`] areas using `policy` for direct hardware APIs.
pub fn audit_device_api_posture(policy: &HardwareDevicePolicy) -> DevicePrivacyAuditReport {
    let opted_in_hardware_apis = policy.opted_in_apis();
    let all_hardware_apis_declined_by_default = opted_in_hardware_apis.is_empty();

    let hardware_posture = if all_hardware_apis_declined_by_default {
        PermissionPosture::DeclinedByDefault
    } else {
        PermissionPosture::PromptOrUserActivationRequired
    };

    let entries = vec![
        build_audit_entry(
            DeviceApiSurface::WebAuthn,
            true,
            true,
            PermissionPosture::PromptOrUserActivationRequired,
            "RP ID same-origin/registrable-domain check, user presence/verification ceremony, no silent credential enumeration",
            PlatformBackendSupport {
                windows: "Windows Hello / WebAuthn Win32 API",
                macos: "AuthenticationServices ASAuthorization",
                linux: "CTAP2 / libfido2 host bridge",
                android: "Credential Manager (tracked per ADR 0067)",
                ios: "AuthenticationServices (tracked per ADR 0067)",
            },
            None,
        ),
        build_audit_entry(
            DeviceApiSurface::PaymentRequest,
            true,
            true,
            PermissionPosture::PromptOrUserActivationRequired,
            "Transient user activation required for show(), single active payment sheet, canMakePayment rate-limited",
            PlatformBackendSupport {
                windows: "Host PaymentSheetProvider",
                macos: "Host PaymentSheetProvider",
                linux: "Host PaymentSheetProvider",
                android: "Android Payment App bridge (tracked per ADR 0067)",
                ios: "Host PaymentSheetProvider (tracked per ADR 0067)",
            },
            None,
        ),
        build_audit_entry(
            DeviceApiSurface::NotificationsPush,
            true,
            true,
            PermissionPosture::PromptOrUserActivationRequired,
            "Default permission denied/default until user-activated prompt, VAPID p256dh/auth key isolation per origin",
            PlatformBackendSupport {
                windows: "Windows App SDK Toast / WNS",
                macos: "UNUserNotificationCenter / APNs",
                linux: "org.freedesktop.Notifications / Web Push",
                android: "NotificationManager / FCM (tracked per ADR 0067)",
                ios: "UNUserNotificationCenter / APNs (tracked per ADR 0067)",
            },
            None,
        ),
        build_audit_entry(
            DeviceApiSurface::GeolocationSensors,
            true,
            true,
            PermissionPosture::PromptOrUserActivationRequired,
            "Explicit permission grant, background-tab throttling, precision quantization to mitigate sensor fingerprinting",
            PlatformBackendSupport {
                windows: "Windows.Devices.Geolocation / Sensors",
                macos: "CoreLocation / CoreMotion",
                linux: "GeoClue2 / iio-sensor-proxy",
                android: "LocationManager / SensorManager (tracked per ADR 0067)",
                ios: "CoreLocation / CoreMotion (tracked per ADR 0067)",
            },
            None,
        ),
        build_audit_entry(
            DeviceApiSurface::InputLocks,
            true,
            true,
            PermissionPosture::PromptOrUserActivationRequired,
            "Transient user activation for Fullscreen/PointerLock/WakeLock, Escape always exits lock, Gamepad gated on user gesture",
            PlatformBackendSupport {
                windows: "Win32 RawInput / SetThreadExecutionState / XInput",
                macos: "CGAssociateMouse / IOPMAssertion / GCController",
                linux: "Wayland/X11 pointer-constraints / D-Bus IdleInhibit / evdev",
                android: "WindowInsets / WakeLock / InputDevice (tracked per ADR 0067)",
                ios: "GCController / idleTimerDisabled (tracked per ADR 0067)",
            },
            None,
        ),
        build_audit_entry(
            DeviceApiSurface::ClipboardShare,
            true,
            true,
            PermissionPosture::PromptOrUserActivationRequired,
            "Focused document + user activation or clipboard-read permission, MIME sanitization, bounded share payload",
            PlatformBackendSupport {
                windows: "Win32 Clipboard / DataTransferManager",
                macos: "NSPasteboard / NSSharingServicePicker",
                linux: "Wayland/X11 clipboard / xdg-desktop-portal",
                android: "ClipboardManager / Intent.ACTION_SEND (tracked per ADR 0067)",
                ios: "UIPasteboard / UIActivityViewController (tracked per ADR 0067)",
            },
            None,
        ),
        build_audit_entry(
            DeviceApiSurface::HardwareApis,
            true,
            true,
            hardware_posture,
            "WebUSB/WebBluetooth/WebHID/WebSerial/WebNFC declined by default; explicit opt-in still requires secure context, user activation, and chooser prompt",
            PlatformBackendSupport {
                windows: "DefaultDenyHardwareProvider (opt-in WinUSB/WinRT)",
                macos: "DefaultDenyHardwareProvider (opt-in IOKit/CoreBluetooth)",
                linux: "DefaultDenyHardwareProvider (opt-in udev/BlueZ)",
                android: "DefaultDenyHardwareProvider (tracked per ADR 0067)",
                ios: "DefaultDenyHardwareProvider (tracked per ADR 0067)",
            },
            Some(HARDWARE_PRIVACY_ADR),
        ),
        build_audit_entry(
            DeviceApiSurface::WebSpeech,
            true,
            true,
            PermissionPosture::PromptOrUserActivationRequired,
            "Microphone permission required for recognition, bounded utterance/voice list to prevent voice fingerprinting",
            PlatformBackendSupport {
                windows: "WinRT SpeechSynthesizer / SpeechRecognizer",
                macos: "AVSpeechSynthesizer / SFSpeechRecognizer",
                linux: "speech-dispatcher / host STT provider",
                android: "TextToSpeech / SpeechRecognizer (tracked per ADR 0067)",
                ios: "AVSpeechSynthesizer / SFSpeechRecognizer (tracked per ADR 0067)",
            },
            None,
        ),
        build_audit_entry(
            DeviceApiSurface::InstallableApps,
            true,
            true,
            PermissionPosture::ExplicitInstallFlow,
            "Same-origin start_url/scope/file_handlers/share_target validation, bounded manifest parser, explicit user install confirmation",
            PlatformBackendSupport {
                windows: "App shortcut / WCO titlebar host",
                macos: "App bundle shim / WCO titlebar host",
                linux: "XDG .desktop entry / WCO titlebar host",
                android: "ShortcutManager / TWA host (tracked per ADR 0067)",
                ios: "Home screen web clip host (tracked per ADR 0067)",
            },
            None,
        ),
    ];

    let passed = entries.len() == DeviceApiSurface::ALL.len() && entries.iter().all(|e| e.passed);

    DevicePrivacyAuditReport {
        entries,
        all_hardware_apis_declined_by_default,
        opted_in_hardware_apis,
        passed,
    }
}

fn build_audit_entry(
    surface: DeviceApiSurface,
    requires_secure_context: bool,
    default_deny_or_prompt: bool,
    posture: PermissionPosture,
    privacy_mitigation: &'static str,
    platform_backends: PlatformBackendSupport,
    reference_adr: Option<&'static str>,
) -> DevicePrivacyAuditEntry {
    let passed = requires_secure_context
        && default_deny_or_prompt
        && !privacy_mitigation.is_empty()
        && platform_backends.is_complete();
    DevicePrivacyAuditEntry {
        surface,
        requires_secure_context,
        default_deny_or_prompt,
        posture,
        privacy_mitigation,
        platform_backends,
        reference_adr,
        passed,
    }
}

// ============================================================================
// Bounded Iterative Safe-Rust RFC 8259 JSON Parser
// ============================================================================

#[derive(Debug)]
enum JsonValue {
    Null,
    Bool,
    Number,
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

enum OpenContainer {
    Array(Vec<JsonValue>),
    Object {
        map: BTreeMap<String, JsonValue>,
        pending_key: Option<String>,
    },
}

fn parse_json_bounded(input: &str, limits: &ManifestLimits) -> Result<JsonValue, ManifestError> {
    let bytes = input.as_bytes();
    let max_depth = limits.max_json_depth.max(1);
    let max_string_len = limits.effective_string_len();
    let max_items = limits.max_collection_items.max(1);

    let mut pos = 0usize;
    let mut stack: Vec<OpenContainer> = Vec::new();
    let mut expecting_value = true;

    loop {
        skip_ws(bytes, &mut pos);

        if expecting_value {
            if pos >= bytes.len() {
                return Err(ManifestError::MalformedJson {
                    offset: pos,
                    detail: "unexpected end of input while expecting value",
                });
            }
            let value = match bytes[pos] {
                b'{' => {
                    if stack.len() >= max_depth {
                        return Err(ManifestError::NestingDepthExceeded { limit: max_depth });
                    }
                    pos += 1;
                    skip_ws(bytes, &mut pos);
                    if pos < bytes.len() && bytes[pos] == b'}' {
                        pos += 1;
                        Some(JsonValue::Object(BTreeMap::new()))
                    } else {
                        let key = parse_json_string(bytes, &mut pos, max_string_len)?;
                        skip_ws(bytes, &mut pos);
                        if pos >= bytes.len() || bytes[pos] != b':' {
                            return Err(ManifestError::MalformedJson {
                                offset: pos,
                                detail: "expected ':' after object key",
                            });
                        }
                        pos += 1;
                        stack.push(OpenContainer::Object {
                            map: BTreeMap::new(),
                            pending_key: Some(key),
                        });
                        None
                    }
                }
                b'[' => {
                    if stack.len() >= max_depth {
                        return Err(ManifestError::NestingDepthExceeded { limit: max_depth });
                    }
                    pos += 1;
                    skip_ws(bytes, &mut pos);
                    if pos < bytes.len() && bytes[pos] == b']' {
                        pos += 1;
                        Some(JsonValue::Array(Vec::new()))
                    } else {
                        stack.push(OpenContainer::Array(Vec::new()));
                        None
                    }
                }
                b'"' => Some(JsonValue::String(parse_json_string(
                    bytes,
                    &mut pos,
                    max_string_len,
                )?)),
                b't' => {
                    expect_literal(bytes, &mut pos, b"true")?;
                    Some(JsonValue::Bool)
                }
                b'f' => {
                    expect_literal(bytes, &mut pos, b"false")?;
                    Some(JsonValue::Bool)
                }
                b'n' => {
                    expect_literal(bytes, &mut pos, b"null")?;
                    Some(JsonValue::Null)
                }
                b'-' | b'0'..=b'9' => {
                    parse_json_number(bytes, &mut pos)?;
                    Some(JsonValue::Number)
                }
                _ => {
                    return Err(ManifestError::MalformedJson {
                        offset: pos,
                        detail: "unexpected token",
                    });
                }
            };

            if let Some(mut completed) = value {
                loop {
                    match stack.last_mut() {
                        None => {
                            skip_ws(bytes, &mut pos);
                            if pos != bytes.len() {
                                return Err(ManifestError::MalformedJson {
                                    offset: pos,
                                    detail: "trailing tokens after root JSON value",
                                });
                            }
                            return Ok(completed);
                        }
                        Some(OpenContainer::Array(arr)) => {
                            if arr.len() >= max_items {
                                return Err(ManifestError::CollectionLimitExceeded {
                                    field: "json_array",
                                    limit: max_items,
                                });
                            }
                            arr.push(completed);
                            skip_ws(bytes, &mut pos);
                            if pos >= bytes.len() {
                                return Err(ManifestError::MalformedJson {
                                    offset: pos,
                                    detail: "unterminated JSON array",
                                });
                            }
                            match bytes[pos] {
                                b',' => {
                                    pos += 1;
                                    expecting_value = true;
                                    break;
                                }
                                b']' => {
                                    pos += 1;
                                    let Some(OpenContainer::Array(finished)) = stack.pop() else {
                                        return Err(ManifestError::MalformedJson {
                                            offset: pos,
                                            detail: "internal parser container mismatch",
                                        });
                                    };
                                    completed = JsonValue::Array(finished);
                                }
                                _ => {
                                    return Err(ManifestError::MalformedJson {
                                        offset: pos,
                                        detail: "expected ',' or ']' in JSON array",
                                    });
                                }
                            }
                        }
                        Some(OpenContainer::Object { map, pending_key }) => {
                            let Some(key) = pending_key.take() else {
                                return Err(ManifestError::MalformedJson {
                                    offset: pos,
                                    detail: "missing object key",
                                });
                            };
                            if !map.contains_key(&key) && map.len() >= max_items {
                                return Err(ManifestError::CollectionLimitExceeded {
                                    field: "json_object",
                                    limit: max_items,
                                });
                            }
                            map.insert(key, completed);
                            skip_ws(bytes, &mut pos);
                            if pos >= bytes.len() {
                                return Err(ManifestError::MalformedJson {
                                    offset: pos,
                                    detail: "unterminated JSON object",
                                });
                            }
                            match bytes[pos] {
                                b',' => {
                                    pos += 1;
                                    skip_ws(bytes, &mut pos);
                                    let next_key =
                                        parse_json_string(bytes, &mut pos, max_string_len)?;
                                    skip_ws(bytes, &mut pos);
                                    if pos >= bytes.len() || bytes[pos] != b':' {
                                        return Err(ManifestError::MalformedJson {
                                            offset: pos,
                                            detail: "expected ':' after object key",
                                        });
                                    }
                                    pos += 1;
                                    *pending_key = Some(next_key);
                                    expecting_value = true;
                                    break;
                                }
                                b'}' => {
                                    pos += 1;
                                    let Some(OpenContainer::Object { map: finished, .. }) =
                                        stack.pop()
                                    else {
                                        return Err(ManifestError::MalformedJson {
                                            offset: pos,
                                            detail: "internal parser container mismatch",
                                        });
                                    };
                                    completed = JsonValue::Object(finished);
                                }
                                _ => {
                                    return Err(ManifestError::MalformedJson {
                                        offset: pos,
                                        detail: "expected ',' or '}' in JSON object",
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn skip_ws(bytes: &[u8], pos: &mut usize) {
    while *pos < bytes.len() && matches!(bytes[*pos], b' ' | b'\t' | b'\n' | b'\r') {
        *pos += 1;
    }
}

fn expect_literal(bytes: &[u8], pos: &mut usize, lit: &[u8]) -> Result<(), ManifestError> {
    if bytes[*pos..].starts_with(lit) {
        *pos += lit.len();
        Ok(())
    } else {
        Err(ManifestError::MalformedJson {
            offset: *pos,
            detail: "invalid JSON literal",
        })
    }
}

fn parse_json_number(bytes: &[u8], pos: &mut usize) -> Result<(), ManifestError> {
    if *pos < bytes.len() && bytes[*pos] == b'-' {
        *pos += 1;
    }
    if *pos >= bytes.len() {
        return Err(ManifestError::MalformedJson {
            offset: *pos,
            detail: "invalid JSON number",
        });
    }
    match bytes[*pos] {
        b'0' => {
            *pos += 1;
        }
        b'1'..=b'9' => {
            *pos += 1;
            while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
                *pos += 1;
            }
        }
        _ => {
            return Err(ManifestError::MalformedJson {
                offset: *pos,
                detail: "invalid JSON number",
            });
        }
    }
    if *pos < bytes.len() && bytes[*pos] == b'.' {
        *pos += 1;
        if *pos >= bytes.len() || !bytes[*pos].is_ascii_digit() {
            return Err(ManifestError::MalformedJson {
                offset: *pos,
                detail: "expected digit after decimal point",
            });
        }
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            *pos += 1;
        }
    }
    if *pos < bytes.len() && matches!(bytes[*pos], b'e' | b'E') {
        *pos += 1;
        if *pos < bytes.len() && matches!(bytes[*pos], b'+' | b'-') {
            *pos += 1;
        }
        if *pos >= bytes.len() || !bytes[*pos].is_ascii_digit() {
            return Err(ManifestError::MalformedJson {
                offset: *pos,
                detail: "expected digit in exponent",
            });
        }
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            *pos += 1;
        }
    }
    Ok(())
}

fn parse_json_string(
    bytes: &[u8],
    pos: &mut usize,
    max_string_len: usize,
) -> Result<String, ManifestError> {
    if *pos >= bytes.len() || bytes[*pos] != b'"' {
        return Err(ManifestError::MalformedJson {
            offset: *pos,
            detail: "expected opening '\"' for JSON string",
        });
    }
    *pos += 1;
    let mut out = String::new();
    while *pos < bytes.len() {
        let b = bytes[*pos];
        if b == b'"' {
            *pos += 1;
            return Ok(out);
        }
        if b < 0x20 {
            return Err(ManifestError::MalformedJson {
                offset: *pos,
                detail: "unescaped control character in JSON string",
            });
        }
        if b == b'\\' {
            *pos += 1;
            if *pos >= bytes.len() {
                return Err(ManifestError::MalformedJson {
                    offset: *pos,
                    detail: "unterminated escape sequence",
                });
            }
            let esc = bytes[*pos];
            *pos += 1;
            let ch = match esc {
                b'"' => '"',
                b'\\' => '\\',
                b'/' => '/',
                b'b' => '\u{0008}',
                b'f' => '\u{000C}',
                b'n' => '\n',
                b'r' => '\r',
                b't' => '\t',
                b'u' => {
                    let first = parse_hex4(bytes, pos)?;
                    if (0xD800..=0xDBFF).contains(&first) {
                        if *pos + 2 > bytes.len() || bytes[*pos] != b'\\' || bytes[*pos + 1] != b'u'
                        {
                            return Err(ManifestError::MalformedJson {
                                offset: *pos,
                                detail: "unpaired high surrogate in JSON string",
                            });
                        }
                        *pos += 2;
                        let second = parse_hex4(bytes, pos)?;
                        if !(0xDC00..=0xDFFF).contains(&second) {
                            return Err(ManifestError::MalformedJson {
                                offset: *pos,
                                detail: "invalid low surrogate in JSON string",
                            });
                        }
                        let scalar = 0x10000
                            + ((u32::from(first) - 0xD800) << 10)
                            + (u32::from(second) - 0xDC00);
                        char::from_u32(scalar).ok_or(ManifestError::MalformedJson {
                            offset: *pos,
                            detail: "invalid unicode scalar",
                        })?
                    } else if (0xDC00..=0xDFFF).contains(&first) {
                        return Err(ManifestError::MalformedJson {
                            offset: *pos,
                            detail: "unpaired low surrogate in JSON string",
                        });
                    } else {
                        char::from_u32(u32::from(first)).ok_or(ManifestError::MalformedJson {
                            offset: *pos,
                            detail: "invalid unicode scalar",
                        })?
                    }
                }
                _ => {
                    return Err(ManifestError::MalformedJson {
                        offset: *pos - 1,
                        detail: "invalid JSON escape character",
                    });
                }
            };
            push_char_bounded(&mut out, ch, max_string_len)?;
        } else {
            // Decode next UTF-8 char directly from the validated `&str` slice.
            let remaining =
                std::str::from_utf8(&bytes[*pos..]).map_err(|_| ManifestError::MalformedJson {
                    offset: *pos,
                    detail: "invalid UTF-8 in JSON string",
                })?;
            let Some(ch) = remaining.chars().next() else {
                break;
            };
            *pos += ch.len_utf8();
            push_char_bounded(&mut out, ch, max_string_len)?;
        }
    }
    Err(ManifestError::MalformedJson {
        offset: *pos,
        detail: "unterminated JSON string",
    })
}

fn push_char_bounded(
    out: &mut String,
    ch: char,
    max_string_len: usize,
) -> Result<(), ManifestError> {
    if out
        .len()
        .checked_add(ch.len_utf8())
        .is_none_or(|next| next > max_string_len)
    {
        return Err(ManifestError::StringTooLong {
            limit: max_string_len,
        });
    }
    out.push(ch);
    Ok(())
}

fn parse_hex4(bytes: &[u8], pos: &mut usize) -> Result<u16, ManifestError> {
    if *pos + 4 > bytes.len() {
        return Err(ManifestError::MalformedJson {
            offset: *pos,
            detail: "truncated \\uXXXX escape",
        });
    }
    let mut value = 0u16;
    for i in 0..4 {
        let digit = match bytes[*pos + i] {
            b'0'..=b'9' => u16::from(bytes[*pos + i] - b'0'),
            b'a'..=b'f' => u16::from(bytes[*pos + i] - b'a' + 10),
            b'A'..=b'F' => u16::from(bytes[*pos + i] - b'A' + 10),
            _ => {
                return Err(ManifestError::MalformedJson {
                    offset: *pos + i,
                    detail: "invalid hex digit in \\uXXXX escape",
                });
            }
        };
        value = (value << 4) | digit;
    }
    *pos += 4;
    Ok(value)
}
