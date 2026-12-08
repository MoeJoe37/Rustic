//! U4 Browser UI/UX verification tests (`ui-v1`):
//! `polish.animations_and_states`, `polish.restraint_audit`.

use rustic_harness::ui_quality::{
    DesignValidationInput, InteractiveState, MotionKind, UiMotionSpec, ValidationCategory,
    audit_html_restraint, resolve_interactive_state, run_design_validation_gate,
};
use rustic_harness::ui_shell::SidebarState;
use rustic_harness::ui_theme::{AppearanceMode, ThemeController};

#[test]
fn restrained_motion_bounds_reduced_motion_and_interactive_states_meet_spec() {
    // 1. Default motion durations obey §16 ranges.
    let motion = UiMotionSpec::for_reduced_motion(false);
    assert!(motion.validate().is_empty());
    assert!((100..=150).contains(&motion.effective_duration_ms(MotionKind::Hover)));
    assert!((120..=180).contains(&motion.effective_duration_ms(MotionKind::Menu)));
    assert!((180..=240).contains(&motion.effective_duration_ms(MotionKind::Sidebar)));
    assert!((150..=220).contains(&motion.effective_duration_ms(MotionKind::Workspace)));
    assert!(
        motion
            .css_transition("background", MotionKind::Hover)
            .contains("120ms")
    );

    // 2. prefers-reduced-motion collapses every transition to 0 ms / "none".
    let reduced = UiMotionSpec::for_reduced_motion(true);
    assert!(reduced.validate().is_empty());
    for kind in MotionKind::ALL {
        assert_eq!(reduced.effective_duration_ms(kind), 0);
        assert_eq!(reduced.css_transition("width", kind), "none");
    }

    // 3. Negative checks reject out-of-range durations and prohibited effects.
    let bad = UiMotionSpec {
        hover_ms: 600,
        allow_bounce: true,
        allow_neon_animations: true,
        allow_flashing: true,
        ..UiMotionSpec::default()
    };
    let errors = bad.validate();
    assert!(errors.len() >= 4);

    // 4. Consistent interactive states across OLED Black, Dark, and Light.
    for mode in [
        AppearanceMode::OledBlack,
        AppearanceMode::Dark,
        AppearanceMode::Light,
    ] {
        let mut ctrl = ThemeController::new(true, false, None, false);
        let _ = ctrl.set_mode(mode);
        let theme = ctrl.theme();

        for state in InteractiveState::ALL {
            let style = resolve_interactive_state(theme, state);
            match state {
                InteractiveState::Focus => {
                    assert!(style.focus_ring);
                    assert_eq!(style.border, Some(theme.palette.focus_indicator));
                    assert!(style.foreground.contrast(style.background) >= 4.5);
                }
                InteractiveState::Disabled => {
                    assert!(!style.interactive);
                    assert_eq!(style.foreground, theme.palette.muted_text);
                }
                InteractiveState::Loading => {
                    assert!(style.loading_indicator);
                    assert!(style.interactive);
                }
                InteractiveState::Hover | InteractiveState::Active | InteractiveState::Selected => {
                    assert!(style.interactive);
                    assert!(style.foreground.contrast(style.background) >= 4.5);
                }
                InteractiveState::Normal => {
                    assert!(style.interactive);
                }
            }
        }
    }
}

#[test]
fn design_validation_gate_rejects_ai_aesthetic_and_passes_clean_surfaces() {
    // Negative audit catches gradients, glassmorphism, neon glow, card clutter, and missing a11y.
    let bad_html = "<div class=\"card\" style=\"background:linear-gradient(purple,blue);\
                    backdrop-filter:blur(12px);box-shadow: 0 0 24px #0ff;\">Fancy</div>";
    let bad_issues = audit_html_restraint("bad-surface", bad_html);
    assert!(bad_issues.len() >= 5);
    assert!(
        bad_issues
            .iter()
            .any(|i| i.category == ValidationCategory::VisualQuality)
    );
    assert!(
        bad_issues
            .iter()
            .any(|i| i.category == ValidationCategory::InteractionQuality)
    );

    // Clean minimalist surface passes full Design Validation Checklist gate.
    let clean_html = "<!doctype html><html><body><main aria-label=\"Browser\" tabindex=\"0\">\
                      <button type=\"button\">Back</button></main></body></html>";
    let motion = UiMotionSpec::for_reduced_motion(false);
    let reduced = UiMotionSpec::for_reduced_motion(true);
    let sidebar = SidebarState::default();
    let windows = [(1920, 1080), (1366, 768)];
    let surfaces = [("clean-shell", clean_html)];

    let report = run_design_validation_gate(&DesignValidationInput {
        motion: &motion,
        reduced_motion: &reduced,
        sidebar: &sidebar,
        window_sizes: &windows,
        rendered_surfaces: &surfaces,
    });
    assert!(report.checks_run >= 15);
    assert!(report.passed(), "unexpected issues: {:?}", report.issues);
}
