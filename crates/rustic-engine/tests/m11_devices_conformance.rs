//! M11 Device & Platform Integration conformance, security, privacy, and budget
//! tests for `devices.apps`, `devices.hardware`, and `devices.conformance`.

use rustic_engine::web_apps::{
    DEFAULT_MAX_MANIFEST_BYTES, DefaultDenyHardwareProvider, DeviceApiSurface, DisplayMode,
    DisplayOverride, HARDWARE_PRIVACY_ADR, HardwareAccessError, HardwareApiDecision,
    HardwareApiKind, HardwareDeviceDescriptor, HardwareDevicePolicy, HardwareDeviceProvider,
    IconPurpose, IconSize, InstallabilityFailure, ManifestError, ManifestLimits, PermissionPosture,
    ShareTargetEnctype, ShareTargetMethod, WindowControlsOverlayState, audit_device_api_posture,
    evaluate_installability, is_url_within_scope, parse_web_app_manifest,
};
use rustic_url::{Origin, Url};

fn doc_url() -> Url {
    Url::parse("https://app.example.test/suite/index.html", None).expect("valid doc url")
}

fn manifest_url() -> Url {
    Url::parse("https://app.example.test/suite/manifest.webmanifest", None)
        .expect("valid manifest url")
}

// ============================================================================
// Installable Web Apps (`devices.apps`) — Positive Tests
// ============================================================================

#[test]
fn parses_full_valid_manifest_with_wco_icons_shortcuts_handlers_and_share_target() {
    let json = r##"{
        "name": "Rustic Notes \uD83D\uDCDD",
        "short_name": "Notes",
        "id": "/suite/notes-app",
        "start_url": "/suite/index.html?source=pwa#top",
        "scope": "/suite/",
        "display": "standalone",
        "display_override": ["window-controls-overlay", "minimal-ui", "unknown-future-mode"],
        "theme_color": "#1a2b3c",
        "background_color": "#ffffff",
        "icons": [
            {
                "src": "icons/icon-192.png",
                "sizes": "192x192 512x512",
                "type": "image/png",
                "purpose": "any maskable"
            },
            {
                "src": "/suite/icons/mono.svg",
                "sizes": "any",
                "type": "image/svg+xml",
                "purpose": "monochrome"
            }
        ],
        "shortcuts": [
            {
                "name": "New Note",
                "short_name": "New",
                "description": "Create a blank note",
                "url": "/suite/new",
                "icons": [
                    { "src": "icons/new.png", "sizes": "96x96" }
                ]
            }
        ],
        "file_handlers": [
            {
                "action": "/suite/open-file",
                "accept": {
                    "text/markdown": [".md", ".markdown"],
                    "text/plain": ".txt"
                }
            }
        ],
        "share_target": {
            "action": "/suite/share-receiver",
            "method": "POST",
            "enctype": "multipart/form-data",
            "params": {
                "title": "shared_title",
                "text": "shared_text",
                "url": "shared_url",
                "files": [
                    {
                        "name": "attachments",
                        "accept": ["image/png", ".md"]
                    }
                ]
            }
        }
    }"##;

    let manifest = parse_web_app_manifest(
        json,
        &manifest_url(),
        &doc_url(),
        &ManifestLimits::default(),
    )
    .expect("valid manifest must parse");

    assert_eq!(manifest.name.as_deref(), Some("Rustic Notes \u{1F4DD}"));
    assert_eq!(manifest.short_name.as_deref(), Some("Notes"));
    assert_eq!(
        manifest.start_url.serialize(),
        "https://app.example.test/suite/index.html?source=pwa#top"
    );
    assert_eq!(
        manifest.scope.serialize(),
        "https://app.example.test/suite/"
    );
    assert_eq!(
        manifest.id.serialize(),
        "https://app.example.test/suite/notes-app"
    );
    assert_eq!(manifest.display, DisplayMode::Standalone);
    assert_eq!(
        manifest.display_override,
        vec![
            DisplayOverride::WindowControlsOverlay,
            DisplayOverride::MinimalUi
        ]
    );
    assert!(manifest.supports_window_controls_overlay());
    assert_eq!(manifest.theme_color.as_deref(), Some("#1a2b3c"));
    assert_eq!(manifest.background_color.as_deref(), Some("#ffffff"));

    assert_eq!(manifest.icons.len(), 2);
    assert_eq!(
        manifest.icons[0].src.serialize(),
        "https://app.example.test/suite/icons/icon-192.png"
    );
    assert_eq!(
        manifest.icons[0].sizes,
        vec![
            IconSize::Dimensions {
                width: 192,
                height: 192
            },
            IconSize::Dimensions {
                width: 512,
                height: 512
            }
        ]
    );
    assert_eq!(
        manifest.icons[0].purpose,
        vec![IconPurpose::Any, IconPurpose::Maskable]
    );
    assert_eq!(manifest.icons[1].sizes, vec![IconSize::Any]);
    assert_eq!(manifest.icons[1].purpose, vec![IconPurpose::Monochrome]);

    assert_eq!(manifest.shortcuts.len(), 1);
    assert_eq!(manifest.shortcuts[0].name, "New Note");
    assert_eq!(
        manifest.shortcuts[0].url.serialize(),
        "https://app.example.test/suite/new"
    );
    assert_eq!(manifest.shortcuts[0].icons.len(), 1);

    assert_eq!(manifest.file_handlers.len(), 1);
    assert_eq!(
        manifest.file_handlers[0].action.serialize(),
        "https://app.example.test/suite/open-file"
    );
    assert_eq!(manifest.file_handlers[0].accept.len(), 2);

    let share = manifest
        .share_target
        .as_ref()
        .expect("share_target present");
    assert_eq!(
        share.action.serialize(),
        "https://app.example.test/suite/share-receiver"
    );
    assert_eq!(share.method, ShareTargetMethod::Post);
    assert_eq!(share.enctype, ShareTargetEnctype::MultipartFormData);
    assert_eq!(share.params.title.as_deref(), Some("shared_title"));
    assert_eq!(share.params.files.len(), 1);
    assert_eq!(share.params.files[0].name, "attachments");

    let report = evaluate_installability(&manifest, true, true);
    assert!(report.installable);
    assert!(report.has_service_worker);
    assert!(report.supports_window_controls_overlay);
    assert!(report.failures.is_empty());

    let wco = WindowControlsOverlayState::for_manifest(&manifest, (80.0, 0.0, 960.0, 40.0));
    assert!(wco.visible);
    assert_eq!(wco.titlebar_area_rect, (80.0, 0.0, 960.0, 40.0));
}

#[test]
fn installability_fails_when_criteria_are_missing() {
    let json = r#"{
        "display": "browser",
        "icons": [
            { "src": "tiny.png", "sizes": "64x64" }
        ]
    }"#;
    let manifest = parse_web_app_manifest(
        json,
        &manifest_url(),
        &doc_url(),
        &ManifestLimits::default(),
    )
    .expect("manifest itself is structurally valid");

    let report = evaluate_installability(&manifest, false, false);
    assert!(!report.installable);
    assert!(!report.has_service_worker);
    assert!(!report.supports_window_controls_overlay);
    assert!(
        report
            .failures
            .contains(&InstallabilityFailure::InsecureContext)
    );
    assert!(
        report
            .failures
            .contains(&InstallabilityFailure::MissingName)
    );
    assert!(
        report
            .failures
            .contains(&InstallabilityFailure::BrowserDisplayMode)
    );
    assert!(
        report
            .failures
            .contains(&InstallabilityFailure::MissingSuitableIcon)
    );

    // WCO stays hidden when manifest does not opt in.
    let wco = WindowControlsOverlayState::for_manifest(&manifest, (0.0, 0.0, 800.0, 32.0));
    assert!(!wco.visible);
    assert_eq!(wco.titlebar_area_rect, (0.0, 0.0, 0.0, 0.0));
}

#[test]
fn window_controls_overlay_rejects_non_finite_or_negative_rect() {
    assert!(!WindowControlsOverlayState::new(true, f64::NAN, 0.0, 100.0, 32.0).visible);
    assert!(!WindowControlsOverlayState::new(true, 0.0, 0.0, -10.0, 32.0).visible);
    assert!(!WindowControlsOverlayState::new(false, 0.0, 0.0, 100.0, 32.0).visible);
}

// ============================================================================
// Installable Web Apps (`devices.apps`) — Security & Negative Tests
// ============================================================================

#[test]
fn rejects_cross_origin_start_url() {
    let json = r#"{
        "name": "Phishing App",
        "start_url": "https://evil.example.test/login"
    }"#;
    let err = parse_web_app_manifest(
        json,
        &manifest_url(),
        &doc_url(),
        &ManifestLimits::default(),
    )
    .expect_err("cross-origin start_url must be rejected");
    assert_eq!(err, ManifestError::CrossOriginStartUrl);
}

#[test]
fn rejects_scope_not_containing_start_url_including_prefix_escape() {
    // Disjoint path
    let json = r#"{
        "name": "Bad Scope",
        "start_url": "/suite/index.html",
        "scope": "/admin/"
    }"#;
    let err = parse_web_app_manifest(
        json,
        &manifest_url(),
        &doc_url(),
        &ManifestLimits::default(),
    )
    .expect_err("scope must contain start_url");
    assert_eq!(err, ManifestError::ScopeDoesNotContainStartUrl);

    // Segment-boundary prefix-escape attempt: scope `/suite` must NOT match `/suite-evil/index.html`
    let evil_start = Url::parse("https://app.example.test/suite-evil/index.html", None).unwrap();
    let scope = Url::parse("https://app.example.test/suite", None).unwrap();
    assert!(!is_url_within_scope(&evil_start, &scope));

    let escape_json = r#"{
        "name": "Prefix Escape",
        "start_url": "/suite-evil/index.html",
        "scope": "/suite"
    }"#;
    let err2 = parse_web_app_manifest(
        escape_json,
        &manifest_url(),
        &doc_url(),
        &ManifestLimits::default(),
    )
    .expect_err("segment-boundary prefix escape must be rejected");
    assert_eq!(err2, ManifestError::ScopeDoesNotContainStartUrl);
}

#[test]
fn rejects_cross_origin_scope_and_id() {
    let cross_scope = r#"{
        "name": "Cross Scope",
        "scope": "https://evil.example.test/"
    }"#;
    assert_eq!(
        parse_web_app_manifest(
            cross_scope,
            &manifest_url(),
            &doc_url(),
            &ManifestLimits::default()
        ),
        Err(ManifestError::CrossOriginScope)
    );

    let cross_id = r#"{
        "name": "Cross Id",
        "id": "https://evil.example.test/app"
    }"#;
    assert_eq!(
        parse_web_app_manifest(
            cross_id,
            &manifest_url(),
            &doc_url(),
            &ManifestLimits::default()
        ),
        Err(ManifestError::CrossOriginId)
    );
}

#[test]
fn rejects_cross_origin_file_handler_share_target_and_shortcut_actions() {
    let cross_fh = r#"{
        "name": "Bad Handler",
        "scope": "/suite/",
        "file_handlers": [
            { "action": "https://evil.example.test/steal", "accept": { "text/plain": [".txt"] } }
        ]
    }"#;
    assert_eq!(
        parse_web_app_manifest(
            cross_fh,
            &manifest_url(),
            &doc_url(),
            &ManifestLimits::default()
        ),
        Err(ManifestError::CrossOriginFileHandlerAction)
    );

    // Same-origin but outside manifest scope must also be rejected for file_handlers
    let out_of_scope_fh = r#"{
        "name": "Out of Scope Handler",
        "scope": "/suite/",
        "file_handlers": [
            { "action": "/other/open", "accept": { "text/plain": [".txt"] } }
        ]
    }"#;
    assert_eq!(
        parse_web_app_manifest(
            out_of_scope_fh,
            &manifest_url(),
            &doc_url(),
            &ManifestLimits::default()
        ),
        Err(ManifestError::CrossOriginFileHandlerAction)
    );

    let cross_share = r#"{
        "name": "Bad Share",
        "share_target": {
            "action": "https://evil.example.test/collect"
        }
    }"#;
    assert_eq!(
        parse_web_app_manifest(
            cross_share,
            &manifest_url(),
            &doc_url(),
            &ManifestLimits::default()
        ),
        Err(ManifestError::CrossOriginShareTargetAction)
    );

    let cross_shortcut = r#"{
        "name": "Bad Shortcut",
        "scope": "/suite/",
        "shortcuts": [
            { "name": "Escape", "url": "https://evil.example.test/phish" }
        ]
    }"#;
    assert_eq!(
        parse_web_app_manifest(
            cross_shortcut,
            &manifest_url(),
            &doc_url(),
            &ManifestLimits::default()
        ),
        Err(ManifestError::CrossOriginOrOutOfScopeShortcut)
    );
}

#[test]
fn rejects_malformed_json_and_non_object_root_and_opaque_origin() {
    let malformed_cases = [
        "{",
        r#"{"name": "unterminated"#,
        r#"{"name": "ok"} trailing"#,
        r#"{"name": "\uD800"}"#,
        r#"{"name": "ok",}"#,
    ];
    for case in malformed_cases {
        let err = parse_web_app_manifest(
            case,
            &manifest_url(),
            &doc_url(),
            &ManifestLimits::default(),
        )
        .expect_err("malformed JSON must fail");
        assert!(
            matches!(err, ManifestError::MalformedJson { .. }),
            "unexpected error for `{case}`: {err:?}"
        );
    }

    assert_eq!(
        parse_web_app_manifest(
            r#"["not", "an", "object"]"#,
            &manifest_url(),
            &doc_url(),
            &ManifestLimits::default()
        ),
        Err(ManifestError::RootNotObject)
    );

    let opaque_doc = Url::parse("about:blank", None).expect("valid about:blank");
    assert_eq!(
        parse_web_app_manifest(
            r#"{"name": "Opaque"}"#,
            &manifest_url(),
            &opaque_doc,
            &ManifestLimits::default()
        ),
        Err(ManifestError::OpaqueDocumentOrigin)
    );
}

#[test]
fn enforces_manifest_byte_string_depth_and_collection_budgets() {
    // 1. Exact byte boundary vs +1 byte
    let limits = ManifestLimits {
        max_manifest_bytes: 32,
        ..ManifestLimits::default()
    };
    let ok_json = r#"{"name":"12345678901234567890"}"#; // 31 bytes
    assert!(parse_web_app_manifest(ok_json, &manifest_url(), &doc_url(), &limits).is_ok());

    let over_json = r#"{"name":"1234567890123456789012"}"#; // 33 bytes
    assert_eq!(
        parse_web_app_manifest(over_json, &manifest_url(), &doc_url(), &limits),
        Err(ManifestError::ManifestTooLarge {
            actual_bytes: over_json.len(),
            limit_bytes: 32,
        })
    );

    // Hard 512 KiB ceiling cannot be bypassed by caller asking for larger limit
    let huge = format!(r#"{{"name":"{}"}}"#, "a".repeat(DEFAULT_MAX_MANIFEST_BYTES));
    let relaxed = ManifestLimits {
        max_manifest_bytes: usize::MAX,
        ..ManifestLimits::default()
    };
    assert!(matches!(
        parse_web_app_manifest(&huge, &manifest_url(), &doc_url(), &relaxed),
        Err(ManifestError::ManifestTooLarge {
            limit_bytes: DEFAULT_MAX_MANIFEST_BYTES,
            ..
        })
    ));

    // 2. String length limit
    let str_limits = ManifestLimits {
        max_string_len: 8,
        ..ManifestLimits::default()
    };
    assert_eq!(
        parse_web_app_manifest(
            r#"{"name":"123456789"}"#,
            &manifest_url(),
            &doc_url(),
            &str_limits
        ),
        Err(ManifestError::StringTooLong { limit: 8 })
    );

    // 3. Nesting depth limit (iterative parser does not stack overflow)
    let depth_limits = ManifestLimits {
        max_json_depth: 4,
        ..ManifestLimits::default()
    };
    let deep = r#"{"a":[[[[1]]]]}"#;
    assert_eq!(
        parse_web_app_manifest(deep, &manifest_url(), &doc_url(), &depth_limits),
        Err(ManifestError::NestingDepthExceeded { limit: 4 })
    );

    // 4. Icons count limit
    let icon_limits = ManifestLimits {
        max_icons: 1,
        ..ManifestLimits::default()
    };
    let two_icons = r#"{
        "name": "App",
        "icons": [
            { "src": "a.png", "sizes": "192x192" },
            { "src": "b.png", "sizes": "512x512" }
        ]
    }"#;
    assert_eq!(
        parse_web_app_manifest(two_icons, &manifest_url(), &doc_url(), &icon_limits),
        Err(ManifestError::CollectionLimitExceeded {
            field: "icons",
            limit: 1,
        })
    );
}

// ============================================================================
// Hardware Device APIs Privacy Policy (`devices.hardware`)
// ============================================================================

#[test]
fn all_five_hardware_apis_are_declined_by_default_citing_adr_0115() {
    let policy = HardwareDevicePolicy::default();
    let mut provider = DefaultDenyHardwareProvider;
    let origin = doc_url().origin();

    for api in HardwareApiKind::ALL {
        match policy.evaluate(api) {
            HardwareApiDecision::DeclinedByDefault {
                api: decided_api,
                reason,
                adr,
            } => {
                assert_eq!(decided_api, api);
                assert!(!reason.is_empty());
                assert_eq!(adr, HARDWARE_PRIVACY_ADR);
            }
            HardwareApiDecision::AllowedWithPrompt { .. } => {
                panic!("hardware API {api:?} must be declined by default");
            }
        }

        let err = provider
            .request_device(api, &origin, &policy, true, true)
            .expect_err("default-deny provider must reject hardware request");
        assert!(matches!(
            err,
            HardwareAccessError::DeclinedByDefault {
                api: err_api,
                adr,
                ..
            } if err_api == api && adr == HARDWARE_PRIVACY_ADR
        ));
    }
}

struct MockEnterpriseHardwareProvider {
    grants: Vec<Origin>,
}

impl HardwareDeviceProvider for MockEnterpriseHardwareProvider {
    fn request_device(
        &mut self,
        api: HardwareApiKind,
        origin: &Origin,
        policy: &HardwareDevicePolicy,
        is_secure_context: bool,
        has_user_activation: bool,
    ) -> Result<Option<HardwareDeviceDescriptor>, HardwareAccessError> {
        policy.authorize_request(api, is_secure_context, has_user_activation)?;
        self.grants.push(origin.clone());
        Ok(Some(HardwareDeviceDescriptor {
            api,
            device_id: "opaque-origin-scoped-handle-1".to_string(),
            display_name: "Enterprise Security Key".to_string(),
            vendor_id: Some(0x1050),
            product_id: Some(0x0407),
        }))
    }

    fn revoke_origin_grants(&mut self, origin: &Origin) {
        self.grants.retain(|o| o != origin);
    }
}

#[test]
fn opt_in_hardware_api_still_enforces_secure_context_and_user_activation() {
    let mut policy = HardwareDevicePolicy::default();
    policy.enable_opt_in(HardwareApiKind::WebHid);

    assert_eq!(
        policy.evaluate(HardwareApiKind::WebHid),
        HardwareApiDecision::AllowedWithPrompt {
            api: HardwareApiKind::WebHid
        }
    );
    // Other 4 APIs remain declined by default
    assert!(!policy.is_opted_in(HardwareApiKind::WebUsb));
    assert!(!policy.is_opted_in(HardwareApiKind::WebBluetooth));
    assert!(!policy.is_opted_in(HardwareApiKind::WebSerial));
    assert!(!policy.is_opted_in(HardwareApiKind::WebNfc));

    // Insecure context rejected
    assert_eq!(
        policy.authorize_request(HardwareApiKind::WebHid, false, true),
        Err(HardwareAccessError::InsecureContext {
            api: HardwareApiKind::WebHid
        })
    );

    // Missing user activation rejected
    assert_eq!(
        policy.authorize_request(HardwareApiKind::WebHid, true, false),
        Err(HardwareAccessError::UserActivationRequired {
            api: HardwareApiKind::WebHid
        })
    );

    // DefaultDenyHardwareProvider still refuses when no host chooser exists
    let origin = doc_url().origin();
    let mut default_provider = DefaultDenyHardwareProvider;
    assert_eq!(
        default_provider.request_device(HardwareApiKind::WebHid, &origin, &policy, true, true),
        Err(HardwareAccessError::HostProviderUnavailable {
            api: HardwareApiKind::WebHid
        })
    );

    // Explicit enterprise host provider succeeds only when all gates pass
    let mut enterprise_provider = MockEnterpriseHardwareProvider { grants: Vec::new() };
    let granted = enterprise_provider
        .request_device(HardwareApiKind::WebHid, &origin, &policy, true, true)
        .expect("opted-in secure user-activated request should prompt")
        .expect("user selected device");
    assert_eq!(granted.api, HardwareApiKind::WebHid);
    assert_eq!(enterprise_provider.grants.len(), 1);

    enterprise_provider.revoke_origin_grants(&origin);
    assert!(enterprise_provider.grants.is_empty());

    // Disabling opt-in restores default-deny
    policy.disable_opt_in(HardwareApiKind::WebHid);
    assert!(matches!(
        policy.evaluate(HardwareApiKind::WebHid),
        HardwareApiDecision::DeclinedByDefault {
            api: HardwareApiKind::WebHid,
            ..
        }
    ));
}

// ============================================================================
// Device API Permission & Privacy Review Audit (`devices.conformance`)
// ============================================================================

#[test]
fn device_api_privacy_audit_passes_with_zero_default_allow_sensitive_surfaces() {
    let default_policy = HardwareDevicePolicy::default();
    let report = audit_device_api_posture(&default_policy);

    assert!(report.passed);
    assert!(report.all_hardware_apis_declined_by_default);
    assert!(report.opted_in_hardware_apis.is_empty());
    assert!(report.has_default_privacy_posture());
    assert_eq!(report.entries.len(), DeviceApiSurface::ALL.len());

    for surface in DeviceApiSurface::ALL {
        let entry = report
            .entries
            .iter()
            .find(|e| e.surface == surface)
            .unwrap_or_else(|| panic!("missing audit entry for {surface:?}"));
        assert!(
            entry.requires_secure_context,
            "{} must require secure context",
            surface.as_str()
        );
        assert!(
            entry.default_deny_or_prompt,
            "{} must enforce default-deny or explicit prompt/user-activation",
            surface.as_str()
        );
        assert!(
            entry.platform_backends.is_complete(),
            "{} must document Windows/macOS/Linux/Android/iOS backends",
            surface.as_str()
        );
        assert!(
            entry.platform_backends.android.contains("ADR 0067")
                && entry.platform_backends.ios.contains("ADR 0067"),
            "{} mobile backends must reference ADR 0067",
            surface.as_str()
        );
        assert!(entry.passed);
    }

    let hw_entry = report
        .entries
        .iter()
        .find(|e| e.surface == DeviceApiSurface::HardwareApis)
        .expect("hardware entry present");
    assert_eq!(hw_entry.posture, PermissionPosture::DeclinedByDefault);
    assert_eq!(hw_entry.reference_adr, Some(HARDWARE_PRIVACY_ADR));
}

#[test]
fn device_api_privacy_audit_tracks_enterprise_hardware_opt_in() {
    let mut policy = HardwareDevicePolicy::default();
    policy.enable_opt_in(HardwareApiKind::WebSerial);

    let report = audit_device_api_posture(&policy);
    assert!(report.passed);
    assert!(!report.all_hardware_apis_declined_by_default);
    assert!(!report.has_default_privacy_posture());
    assert_eq!(
        report.opted_in_hardware_apis,
        vec![HardwareApiKind::WebSerial]
    );

    let hw_entry = report
        .entries
        .iter()
        .find(|e| e.surface == DeviceApiSurface::HardwareApis)
        .expect("hardware entry present");
    assert_eq!(
        hw_entry.posture,
        PermissionPosture::PromptOrUserActivationRequired
    );
}
