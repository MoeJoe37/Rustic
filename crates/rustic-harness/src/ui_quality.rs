//! Restrained motion system, consistent interactive states, and the automated
//! Design Validation Checklist gate (`ui-v1` U4: `polish.animations_and_states`,
//! `polish.restraint_audit`).
//!
//! Follows `docs/UI_UX_SPEC.md` §2, §16, and §18:
//! - Transition durations stay subtle and bounded:
//!   - Hover states: 100–150 ms
//!   - Menus: 120–180 ms
//!   - Sidebar: 180–240 ms
//!   - Workspace transitions: 150–220 ms
//! - Full `prefers-reduced-motion` compliance collapses every transition to
//!   `0 ms` / `none`.
//! - Every component shares consistent visual feedback across Hover, Active,
//!   Focus, Selected, Disabled, and Loading states.
//! - The Design Validation Gate checks OLED `#000000` fidelity, system-aware
//!   live switching, restraint (zero gradients, neon glows, glassmorphism, or
//!   card clutter), desktop proportions, keyboard accessibility, and
//!   cross-surface palette consistency.

use crate::tokens::Rgb;
use crate::ui_shell::{DesktopLayoutMetrics, SidebarState};
use crate::ui_theme::{
    AppearanceMode, BrowserSurface, ResolvedAppearance, ThemeController, UiTheme,
};

// ---------------------------------------------------------------------------
// 1. Restrained Motion & Interactive States (`polish.animations_and_states`)
// ---------------------------------------------------------------------------

/// Minimum hover transition duration in ms (`docs/UI_UX_SPEC.md` §16).
pub const HOVER_DURATION_MIN_MS: u32 = 100;
/// Default hover transition duration in ms.
pub const HOVER_DURATION_DEFAULT_MS: u32 = 120;
/// Maximum hover transition duration in ms.
pub const HOVER_DURATION_MAX_MS: u32 = 150;

/// Minimum menu transition duration in ms (`docs/UI_UX_SPEC.md` §16).
pub const MENU_DURATION_MIN_MS: u32 = 120;
/// Default menu transition duration in ms.
pub const MENU_DURATION_DEFAULT_MS: u32 = 150;
/// Maximum menu transition duration in ms.
pub const MENU_DURATION_MAX_MS: u32 = 180;

/// Minimum sidebar transition duration in ms (`docs/UI_UX_SPEC.md` §16).
pub const SIDEBAR_DURATION_MIN_MS: u32 = 180;
/// Default sidebar transition duration in ms.
pub const SIDEBAR_DURATION_DEFAULT_MS: u32 = 200;
/// Maximum sidebar transition duration in ms.
pub const SIDEBAR_DURATION_MAX_MS: u32 = 240;

/// Minimum workspace transition duration in ms (`docs/UI_UX_SPEC.md` §16).
pub const WORKSPACE_DURATION_MIN_MS: u32 = 150;
/// Default workspace transition duration in ms.
pub const WORKSPACE_DURATION_DEFAULT_MS: u32 = 180;
/// Maximum workspace transition duration in ms.
pub const WORKSPACE_DURATION_MAX_MS: u32 = 220;

/// Motion category with bounded timing rules (`docs/UI_UX_SPEC.md` §16).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum MotionKind {
    /// Interactive hover states (100–150 ms).
    Hover,
    /// Context menus and floating panels (120–180 ms).
    Menu,
    /// Sidebar expand/collapse (180–240 ms).
    Sidebar,
    /// Workspace transitions (150–220 ms).
    Workspace,
}

impl MotionKind {
    /// All four motion categories specified in §16.
    pub const ALL: [Self; 4] = [Self::Hover, Self::Menu, Self::Sidebar, Self::Workspace];

    /// Allowed inclusive `(min_ms, max_ms)` timing range when motion is enabled.
    #[must_use]
    pub const fn range_ms(self) -> (u32, u32) {
        match self {
            Self::Hover => (HOVER_DURATION_MIN_MS, HOVER_DURATION_MAX_MS),
            Self::Menu => (MENU_DURATION_MIN_MS, MENU_DURATION_MAX_MS),
            Self::Sidebar => (SIDEBAR_DURATION_MIN_MS, SIDEBAR_DURATION_MAX_MS),
            Self::Workspace => (WORKSPACE_DURATION_MIN_MS, WORKSPACE_DURATION_MAX_MS),
        }
    }

    /// Default restrained duration in ms.
    #[must_use]
    pub const fn default_ms(self) -> u32 {
        match self {
            Self::Hover => HOVER_DURATION_DEFAULT_MS,
            Self::Menu => MENU_DURATION_DEFAULT_MS,
            Self::Sidebar => SIDEBAR_DURATION_DEFAULT_MS,
            Self::Workspace => WORKSPACE_DURATION_DEFAULT_MS,
        }
    }
}

/// Restrained easing curves permitted by `docs/UI_UX_SPEC.md` §16 (no bounce).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum MotionEasing {
    /// Fast response settling cleanly into place.
    #[default]
    EaseOut,
    /// Balanced symmetric easing for sidebar/workspace shifts.
    EaseInOut,
    /// Linear opacity cross-fade.
    Linear,
}

impl MotionEasing {
    /// CSS timing function string.
    #[must_use]
    pub const fn as_css(self) -> &'static str {
        match self {
            Self::EaseOut => "cubic-bezier(0.2, 0, 0, 1)",
            Self::EaseInOut => "cubic-bezier(0.4, 0, 0.2, 1)",
            Self::Linear => "linear",
        }
    }
}

/// Complete motion timing and reduced-motion contract (`polish.animations_and_states`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UiMotionSpec {
    /// Hover state transition duration in ms (100–150 ms).
    pub hover_ms: u32,
    /// Menu transition duration in ms (120–180 ms).
    pub menu_ms: u32,
    /// Sidebar transition duration in ms (180–240 ms).
    pub sidebar_ms: u32,
    /// Workspace transition duration in ms (150–220 ms).
    pub workspace_ms: u32,
    /// Restrained easing curve.
    pub easing: MotionEasing,
    /// Honors OS `prefers-reduced-motion` when `true`.
    pub reduced_motion: bool,
    /// Prohibited: bouncing / spring overshoot animations.
    pub allow_bounce: bool,
    /// Prohibited: excessive scaling animations.
    pub allow_excessive_scaling: bool,
    /// Prohibited: neon / glowing border animations.
    pub allow_neon_animations: bool,
    /// Prohibited: flashing indicators.
    pub allow_flashing: bool,
}

impl Default for UiMotionSpec {
    fn default() -> Self {
        Self::for_reduced_motion(false)
    }
}

impl UiMotionSpec {
    /// Construct a spec-compliant motion configuration for the given
    /// `prefers-reduced-motion` flag.
    #[must_use]
    pub const fn for_reduced_motion(reduced_motion: bool) -> Self {
        Self {
            hover_ms: HOVER_DURATION_DEFAULT_MS,
            menu_ms: MENU_DURATION_DEFAULT_MS,
            sidebar_ms: SIDEBAR_DURATION_DEFAULT_MS,
            workspace_ms: WORKSPACE_DURATION_DEFAULT_MS,
            easing: MotionEasing::EaseOut,
            reduced_motion,
            allow_bounce: false,
            allow_excessive_scaling: false,
            allow_neon_animations: false,
            allow_flashing: false,
        }
    }

    /// Configured duration for `kind` before reduced-motion collapsing.
    #[must_use]
    pub const fn configured_duration_ms(&self, kind: MotionKind) -> u32 {
        match kind {
            MotionKind::Hover => self.hover_ms,
            MotionKind::Menu => self.menu_ms,
            MotionKind::Sidebar => self.sidebar_ms,
            MotionKind::Workspace => self.workspace_ms,
        }
    }

    /// Effective runtime transition duration in ms (`0` under reduced motion).
    #[must_use]
    pub const fn effective_duration_ms(&self, kind: MotionKind) -> u32 {
        if self.reduced_motion {
            0
        } else {
            self.configured_duration_ms(kind)
        }
    }

    /// Format a CSS `transition` declaration for `property`, emitting `"none"`
    /// whenever `prefers-reduced-motion` is active.
    #[must_use]
    pub fn css_transition(&self, property: &str, kind: MotionKind) -> String {
        if self.reduced_motion {
            "none".to_string()
        } else {
            format!(
                "{property} {}ms {}",
                self.effective_duration_ms(kind),
                self.easing.as_css()
            )
        }
    }

    /// Validate all timing bounds and prohibited-motion invariants.
    #[must_use]
    pub fn validate(&self) -> Vec<String> {
        let mut issues = Vec::new();
        for kind in MotionKind::ALL {
            let (min_ms, max_ms) = kind.range_ms();
            let configured = self.configured_duration_ms(kind);
            if configured < min_ms || configured > max_ms {
                issues.push(format!(
                    "{kind:?} duration {configured}ms outside spec range {min_ms}..={max_ms}ms"
                ));
            }
            if self.reduced_motion && self.effective_duration_ms(kind) != 0 {
                issues.push(format!(
                    "{kind:?} must collapse to 0ms under prefers-reduced-motion"
                ));
            }
        }
        if self.allow_bounce {
            issues.push("bouncing animations are prohibited".to_string());
        }
        if self.allow_excessive_scaling {
            issues.push("excessive scaling animations are prohibited".to_string());
        }
        if self.allow_neon_animations {
            issues.push("neon animations are prohibited".to_string());
        }
        if self.allow_flashing {
            issues.push("flashing indicators are prohibited".to_string());
        }
        issues
    }
}

/// Interactive feedback states required across browser controls
/// (`docs/UI_UX_SPEC.md` §16).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum InteractiveState {
    /// Resting state.
    Normal,
    /// Pointer hover state.
    Hover,
    /// Pressed / active interaction state.
    Active,
    /// Keyboard focus state.
    Focus,
    /// Selected tab / workspace / option state.
    Selected,
    /// Unavailable / disabled state.
    Disabled,
    /// Subtle non-flashing loading state.
    Loading,
}

impl InteractiveState {
    /// All seven consistent interactive states.
    pub const ALL: [Self; 7] = [
        Self::Normal,
        Self::Hover,
        Self::Active,
        Self::Focus,
        Self::Selected,
        Self::Disabled,
        Self::Loading,
    ];
}

/// Resolved visual tokens for a given [`InteractiveState`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InteractiveStateStyle {
    /// Surface background color.
    pub background: Rgb,
    /// Text / icon foreground color.
    pub foreground: Rgb,
    /// Optional subtle 1 px border or focus ring color.
    pub border: Option<Rgb>,
    /// Whether a visible keyboard focus ring is drawn.
    pub focus_ring: bool,
    /// Whether the control accepts pointer/keyboard activation.
    pub interactive: bool,
    /// Whether a subtle (non-flashing) loading indicator is shown.
    pub loading_indicator: bool,
}

/// Resolve consistent visual feedback tokens for `state` from `theme`
/// (`polish.animations_and_states`).
#[must_use]
pub const fn resolve_interactive_state(
    theme: &UiTheme,
    state: InteractiveState,
) -> InteractiveStateStyle {
    let p = &theme.palette;
    match state {
        InteractiveState::Normal => InteractiveStateStyle {
            background: p.sidebar_bg,
            foreground: p.secondary_text,
            border: None,
            focus_ring: false,
            interactive: true,
            loading_indicator: false,
        },
        InteractiveState::Hover => InteractiveStateStyle {
            background: p.hover_bg,
            foreground: p.primary_text,
            border: None,
            focus_ring: false,
            interactive: true,
            loading_indicator: false,
        },
        InteractiveState::Active => InteractiveStateStyle {
            background: p.active_tab_bg,
            foreground: p.primary_text,
            border: Some(p.subtle_border),
            focus_ring: false,
            interactive: true,
            loading_indicator: false,
        },
        InteractiveState::Focus => InteractiveStateStyle {
            background: p.secondary_surface,
            foreground: p.primary_text,
            border: Some(p.focus_indicator),
            focus_ring: true,
            interactive: true,
            loading_indicator: false,
        },
        InteractiveState::Selected => InteractiveStateStyle {
            background: p.active_tab_bg,
            foreground: p.primary_text,
            border: Some(p.subtle_border),
            focus_ring: false,
            interactive: true,
            loading_indicator: false,
        },
        InteractiveState::Disabled => InteractiveStateStyle {
            background: p.sidebar_bg,
            foreground: p.muted_text,
            border: None,
            focus_ring: false,
            interactive: false,
            loading_indicator: false,
        },
        InteractiveState::Loading => InteractiveStateStyle {
            background: p.secondary_surface,
            foreground: p.secondary_text,
            border: Some(p.subtle_border),
            focus_ring: false,
            interactive: true,
            loading_indicator: true,
        },
    }
}

// ---------------------------------------------------------------------------
// 2. Automated Design Validation Checklist Gate (`polish.restraint_audit`)
// ---------------------------------------------------------------------------

/// Five checklist categories from `docs/UI_UX_SPEC.md` §18.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ValidationCategory {
    /// Restraint, typography, spacing, and visual hierarchy.
    VisualQuality,
    /// True OLED `#000000`, Follow System default, designed Light mode, smooth transitions.
    OledBehavior,
    /// Sidebar/toolbar proportions and dominant viewport across desktop resolutions.
    LayoutQuality,
    /// Consistent states, restrained motion, reduced motion, and keyboard accessibility.
    InteractionQuality,
    /// Single design system across all 11 surfaces without card clutter or decoration.
    Consistency,
}

/// Single failed check reported by the Design Validation Gate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidationIssue {
    /// Checklist category.
    pub category: ValidationCategory,
    /// Short stable check identifier.
    pub check: &'static str,
    /// Human-readable explanation of the violation.
    pub detail: String,
}

/// Summary report returned by [`run_design_validation_gate`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DesignValidationReport {
    /// Total discrete checklist assertions executed.
    pub checks_run: usize,
    /// Any detected violations (empty when the gate passes).
    pub issues: Vec<ValidationIssue>,
}

impl DesignValidationReport {
    /// Whether every Design Validation Checklist check passed with zero issues.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.issues.is_empty()
    }
}

/// Forbidden decorative/AI-aesthetic CSS patterns (`docs/UI_UX_SPEC.md` §2 & §18).
const FORBIDDEN_CSS_PATTERNS: [(&str, &str); 9] = [
    ("linear-gradient", "prohibited gradient fill"),
    ("radial-gradient", "prohibited radial gradient"),
    ("conic-gradient", "prohibited conic gradient"),
    ("backdrop-filter", "prohibited glassmorphism backdrop blur"),
    (
        "-webkit-backdrop-filter",
        "prohibited glassmorphism backdrop blur",
    ),
    ("box-shadow:0 0 ", "prohibited neon glow shadow"),
    ("box-shadow: 0 0 ", "prohibited neon glow shadow"),
    ("text-shadow:0 0 ", "prohibited glowing text"),
    ("class=\"card\"", "prohibited decorative card clutter"),
];

/// Audit a rendered browser UI surface's HTML/CSS for restraint and basic
/// keyboard accessibility (`polish.restraint_audit`).
#[must_use]
pub fn audit_html_restraint(surface_name: &str, html: &str) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    let lower = html.to_ascii_lowercase();

    for (pattern, reason) in FORBIDDEN_CSS_PATTERNS {
        if lower.contains(pattern) {
            issues.push(ValidationIssue {
                category: ValidationCategory::VisualQuality,
                check: "restraint.forbidden_pattern",
                detail: format!("{surface_name}: contains `{pattern}` ({reason})"),
            });
        }
    }

    if !lower.contains("aria-label=") && !lower.contains("role=") {
        issues.push(ValidationIssue {
            category: ValidationCategory::InteractionQuality,
            check: "accessibility.landmarks",
            detail: format!("{surface_name}: missing ARIA landmark or role"),
        });
    }

    if !lower.contains("tabindex=") && !lower.contains("<button") && !lower.contains("<select") {
        issues.push(ValidationIssue {
            category: ValidationCategory::InteractionQuality,
            check: "accessibility.keyboard_focus",
            detail: format!("{surface_name}: missing keyboard-focusable controls"),
        });
    }

    issues
}

/// Inputs audited together by [`run_design_validation_gate`].
pub struct DesignValidationInput<'a> {
    /// Motion spec with normal transitions enabled.
    pub motion: &'a UiMotionSpec,
    /// Motion spec with `prefers-reduced-motion` enabled.
    pub reduced_motion: &'a UiMotionSpec,
    /// Sidebar state audited for desktop proportions.
    pub sidebar: &'a SidebarState,
    /// Desktop window resolutions audited (e.g. `1920x1080`, `1366x768`).
    pub window_sizes: &'a [(u32, u32)],
    /// Rendered UI surface HTML artifacts `(name, html)` audited for restraint.
    pub rendered_surfaces: &'a [(&'a str, &'a str)],
}

/// Execute the full automated Design Validation Checklist gate
/// (`docs/UI_UX_SPEC.md` §18, `polish.restraint_audit`).
#[must_use]
pub fn run_design_validation_gate(input: &DesignValidationInput<'_>) -> DesignValidationReport {
    let mut issues = Vec::new();
    let mut checks_run = 0_usize;

    // 1. OLED Behavior & Follow System default (§3 & §18).
    let mut ctrl = ThemeController::new(true, false, None, false);
    checks_run += 1;
    if ctrl.theme().mode != AppearanceMode::FollowSystem {
        issues.push(ValidationIssue {
            category: ValidationCategory::OledBehavior,
            check: "oled.follow_system_default",
            detail: "default appearance mode must be FollowSystem".to_string(),
        });
    }

    checks_run += 1;
    if ctrl.theme().resolved != ResolvedAppearance::OledBlack
        || ctrl.theme().palette.primary_bg != Rgb::hex(0x000000)
    {
        issues.push(ValidationIssue {
            category: ValidationCategory::OledBehavior,
            check: "oled.true_black_canvas",
            detail: "OS dark mode must resolve to true #000000 OLED Black".to_string(),
        });
    }

    // Live OS switch to light mode must produce designed off-white Light without restart/shift.
    let transition = ctrl.on_os_appearance_change(false, false, None, false);
    checks_run += 1;
    match transition {
        Some(tr)
            if tr.to == ResolvedAppearance::Light
                && !tr.causes_layout_shift
                && !tr.requires_restart => {}
        _ => issues.push(ValidationIssue {
            category: ValidationCategory::OledBehavior,
            check: "oled.live_os_transition",
            detail: "live OS appearance switch must update cleanly without shift or restart"
                .to_string(),
        }),
    }

    checks_run += 1;
    if ctrl.theme().palette.primary_bg == Rgb::hex(0xFFFFFF)
        || ctrl.theme().palette.primary_bg == Rgb::hex(0x000000)
    {
        issues.push(ValidationIssue {
            category: ValidationCategory::OledBehavior,
            check: "light.purpose_designed_canvas",
            detail: "Light appearance must use clean off-white canvas rather than raw inversion"
                .to_string(),
        });
    }

    // 2. Cross-surface palette consistency across OLED Black, Dark, and Light (§3 & §18).
    for mode in [
        AppearanceMode::OledBlack,
        AppearanceMode::Dark,
        AppearanceMode::Light,
    ] {
        let mut mode_ctrl = ThemeController::new(true, false, None, false);
        let _ = mode_ctrl.set_mode(mode);
        let theme = mode_ctrl.theme();
        checks_run += 1;
        for violation in theme.consistency_violations() {
            issues.push(ValidationIssue {
                category: ValidationCategory::Consistency,
                check: "consistency.surface_palette",
                detail: format!("{mode:?}: {violation}"),
            });
        }

        // Verify all 11 surfaces resolve and active/focus states maintain readable contrast.
        checks_run += 1;
        for surface in BrowserSurface::ALL {
            let bg = theme.surface_background(surface);
            if theme.palette.primary_text.contrast(bg) < 4.5 {
                issues.push(ValidationIssue {
                    category: ValidationCategory::Consistency,
                    check: "consistency.surface_contrast",
                    detail: format!("{mode:?} {surface:?} below 4.5:1 primary text contrast"),
                });
            }
        }

        checks_run += 1;
        for state in [
            InteractiveState::Hover,
            InteractiveState::Active,
            InteractiveState::Focus,
            InteractiveState::Selected,
        ] {
            let style = resolve_interactive_state(theme, state);
            if style.foreground.contrast(style.background) < 4.5 {
                issues.push(ValidationIssue {
                    category: ValidationCategory::InteractionQuality,
                    check: "interaction.state_contrast",
                    detail: format!("{mode:?} {state:?} contrast below 4.5:1"),
                });
            }
        }
    }

    // 3. Layout proportions across desktop window sizes (§4 & §18).
    for &(w, h) in input.window_sizes {
        checks_run += 1;
        let metrics = DesktopLayoutMetrics::compute(w, h, input.sidebar);
        if metrics.viewport_area_ratio() < 0.70 {
            issues.push(ValidationIssue {
                category: ValidationCategory::LayoutQuality,
                check: "layout.dominant_viewport",
                detail: format!(
                    "{w}x{h}: viewport area ratio {:.2} below 0.70 dominance threshold",
                    metrics.viewport_area_ratio()
                ),
            });
        }
    }

    // 4. Restrained motion & prefers-reduced-motion compliance (§16 & §18).
    checks_run += 1;
    for err in input.motion.validate() {
        issues.push(ValidationIssue {
            category: ValidationCategory::InteractionQuality,
            check: "motion.normal_bounds",
            detail: err,
        });
    }
    checks_run += 1;
    if !input.reduced_motion.reduced_motion {
        issues.push(ValidationIssue {
            category: ValidationCategory::InteractionQuality,
            check: "motion.reduced_flag",
            detail: "reduced_motion spec must set reduced_motion = true".to_string(),
        });
    }
    for err in input.reduced_motion.validate() {
        issues.push(ValidationIssue {
            category: ValidationCategory::InteractionQuality,
            check: "motion.reduced_bounds",
            detail: err,
        });
    }

    // 5. Rendered surface restraint & keyboard accessibility audit (§2 & §18).
    for &(name, html) in input.rendered_surfaces {
        checks_run += 1;
        issues.extend(audit_html_restraint(name, html));
    }

    DesignValidationReport { checks_run, issues }
}
