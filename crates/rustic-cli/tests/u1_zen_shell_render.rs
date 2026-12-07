//! Integration test verifying the rendered Zen-inspired desktop shell in
//! OLED Black and Light themes obeys `docs/UI_UX_SPEC.md` restraint rules and
//! exposes accessible landmarks.

use rustic_a11y::{LiveState, Role, TreeLimits};
use rustic_cli::zen_shell::render_zen_shell_html;
use rustic_harness::ui_shell::{DesktopShellState, SecurityIndicator};
use rustic_harness::ui_theme::{AppearanceMode, ThemeController};
use rustic_html::HtmlDocumentParser;

#[test]
fn zen_shell_renders_true_oled_black_and_light_with_restraint_and_landmarks() {
    let mut shell = DesktopShellState::default();
    shell.toolbar.address_bar.text = "https://rust-lang.org".into();
    shell.toolbar.address_bar.security = SecurityIndicator::Secure;
    shell.toolbar.address_bar.focus();

    let mut ctrl = ThemeController::new(true, false, None, false);
    let oled_html = render_zen_shell_html(ctrl.theme(), &shell, 1920, 1080, "Welcome");

    // True OLED Black primary canvas and charcoal sidebar.
    assert!(oled_html.contains("--bg-primary:#000000"));
    assert!(oled_html.contains("--bg-sidebar:#050505"));
    assert!(oled_html.contains("Personal"));
    assert!(oled_html.contains("Development"));
    assert!(oled_html.contains("https://rust-lang.org"));

    // Strict restraint: zero gradients, glassmorphism, or neon glow shadows.
    for forbidden in [
        "linear-gradient",
        "radial-gradient",
        "backdrop-filter",
        "box-shadow",
    ] {
        assert!(
            !oled_html.contains(forbidden),
            "Zen shell must not use prohibited decorative CSS `{forbidden}`"
        );
    }

    // Switch live to Light theme and verify clean off-white canvas.
    ctrl.set_mode(AppearanceMode::Light);
    let light_html = render_zen_shell_html(ctrl.theme(), &shell, 1366, 768, "Welcome");
    assert!(light_html.contains("--bg-primary:#FAFAFA"));

    // Verify accessibility tree landmarks (Navigation, Toolbar, Main) and focusable controls.
    let mut parser = HtmlDocumentParser::default();
    parser.feed(oled_html.as_bytes()).expect("feed zen shell");
    let parsed = parser.finish().expect("finish zen shell");
    let ax = rustic_a11y::build(
        parsed.document(),
        None,
        &LiveState::default(),
        TreeLimits::default(),
    );
    assert!(ax.nodes.iter().any(|n| n.role == Role::Navigation));
    assert!(ax.nodes.iter().any(|n| n.role == Role::Main));
    assert!(ax.nodes.iter().filter(|n| n.states.focusable).count() >= 12);
}
