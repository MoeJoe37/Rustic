//! Zen-inspired, system-aware OLED Black & Light design system tokens
//! (`ui-v1`: `tokens.system_theme`, `tokens.oled_palette`,
//! `tokens.light_palette`, `tokens.accent_and_consistency`,
//! `tokens.typography_icons_spacing`).
//!
//! Follows `docs/UI_UX_SPEC.md` §3, §14, and §15:
//! - Default mode is [`AppearanceMode::FollowSystem`]: OS dark mode maps to
//!   true OLED Black (`#000000` primary canvas), OS light mode maps to a
//!   purpose-designed off-white Light palette.
//! - Live OS appearance changes update the active [`UiTheme`] without restart,
//!   layout shift, or flash.
//! - Every browser surface shares one controlled palette, one system font
//!   stack, one consistent line-icon set, and a strict 4 px spacing grid.

use crate::tokens::Rgb;

/// User-selectable appearance mode (`docs/UI_UX_SPEC.md` §3).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum AppearanceMode {
    /// Follow the operating system's light/dark preference (default).
    #[default]
    FollowSystem,
    /// True OLED Black (`#000000` primary background).
    OledBlack,
    /// Charcoal dark appearance.
    Dark,
    /// Purpose-designed light appearance.
    Light,
}

impl AppearanceMode {
    /// All four modes in appearance selector display order.
    pub const ALL: [Self; 4] = [Self::FollowSystem, Self::OledBlack, Self::Dark, Self::Light];

    /// Display label for the appearance selector.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::FollowSystem => "Follow System",
            Self::OledBlack => "OLED Black",
            Self::Dark => "Dark",
            Self::Light => "Light",
        }
    }

    /// Resolve this mode against live OS appearance signals.
    ///
    /// When [`Self::FollowSystem`] is active:
    /// - OS dark mode resolves to [`ResolvedAppearance::OledBlack`].
    /// - OS light mode resolves to [`ResolvedAppearance::Light`].
    ///
    /// Manual modes override OS detection until [`Self::FollowSystem`] is
    /// selected again, except OS high contrast which always takes accessibility
    /// precedence.
    #[must_use]
    pub const fn resolve(self, os_dark: bool, os_high_contrast: bool) -> ResolvedAppearance {
        if os_high_contrast {
            return ResolvedAppearance::HighContrast;
        }
        match self {
            Self::FollowSystem => {
                if os_dark {
                    ResolvedAppearance::OledBlack
                } else {
                    ResolvedAppearance::Light
                }
            }
            Self::OledBlack => ResolvedAppearance::OledBlack,
            Self::Dark => ResolvedAppearance::Dark,
            Self::Light => ResolvedAppearance::Light,
        }
    }
}

/// Concrete resolved appearance rendered by the browser shell.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ResolvedAppearance {
    /// True OLED Black (`#000000` primary canvas + charcoal hierarchy).
    OledBlack,
    /// Restrained charcoal dark palette.
    Dark,
    /// Purpose-designed clean off-white light palette.
    Light,
    /// High-contrast accessibility palette.
    HighContrast,
}

/// Complete surface and text palette for the desktop browser chrome
/// (`docs/UI_UX_SPEC.md` §3).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UiPalette {
    /// Primary application background, empty viewport, frame, new-tab canvas.
    pub primary_bg: Rgb,
    /// Left vertical sidebar background.
    pub sidebar_bg: Rgb,
    /// Secondary surface (toolbar, input wells).
    pub secondary_surface: Rgb,
    /// Elevated surface (menus, popovers, dropdowns).
    pub elevated_surface: Rgb,
    /// Hover background for tabs, menu items and buttons.
    pub hover_bg: Rgb,
    /// Active tab background.
    pub active_tab_bg: Rgb,
    /// Primary readable text.
    pub primary_text: Rgb,
    /// Secondary text (inactive tabs, descriptions).
    pub secondary_text: Rgb,
    /// Muted text (timestamps, hints, shortcuts).
    pub muted_text: Rgb,
    /// Subtle separators and input borders.
    pub subtle_border: Rgb,
    /// Focus ring / sparse active indicator color (OS or custom accent).
    pub focus_indicator: Rgb,
}

/// True OLED Black palette from `docs/UI_UX_SPEC.md` §3.
pub const OLED_BLACK_PALETTE: UiPalette = UiPalette {
    primary_bg: Rgb::hex(0x000000),
    sidebar_bg: Rgb::hex(0x050505),
    secondary_surface: Rgb::hex(0x0B0B0B),
    elevated_surface: Rgb::hex(0x111111),
    hover_bg: Rgb::hex(0x191919),
    active_tab_bg: Rgb::hex(0x202020),
    primary_text: Rgb::hex(0xF2F2F2),
    secondary_text: Rgb::hex(0xA1A1AA),
    muted_text: Rgb::hex(0x71717A),
    subtle_border: Rgb::hex(0x242424),
    focus_indicator: Rgb::hex(0x3B82F6),
};

/// Restrained charcoal Dark palette (for users who manually select Dark).
pub const DARK_PALETTE: UiPalette = UiPalette {
    primary_bg: Rgb::hex(0x121214),
    sidebar_bg: Rgb::hex(0x17171A),
    secondary_surface: Rgb::hex(0x1C1C20),
    elevated_surface: Rgb::hex(0x232328),
    hover_bg: Rgb::hex(0x2A2A30),
    active_tab_bg: Rgb::hex(0x32323A),
    primary_text: Rgb::hex(0xF2F2F4),
    secondary_text: Rgb::hex(0xA1A1AA),
    muted_text: Rgb::hex(0x787882),
    subtle_border: Rgb::hex(0x2E2E36),
    focus_indicator: Rgb::hex(0x60A5FA),
};

/// Purpose-designed Light palette: clean off-white canvas, neutral-gray
/// surfaces, dark readable typography, subtle separators (never inverted dark).
pub const LIGHT_PALETTE: UiPalette = UiPalette {
    primary_bg: Rgb::hex(0xFAFAFA),
    sidebar_bg: Rgb::hex(0xF4F4F5),
    secondary_surface: Rgb::hex(0xEFEFF1),
    elevated_surface: Rgb::hex(0xFFFFFF),
    hover_bg: Rgb::hex(0xE7E7EA),
    active_tab_bg: Rgb::hex(0xE0E0E5),
    primary_text: Rgb::hex(0x18181B),
    secondary_text: Rgb::hex(0x52525B),
    muted_text: Rgb::hex(0x71717A),
    subtle_border: Rgb::hex(0xE4E4E7),
    focus_indicator: Rgb::hex(0x2563EB),
};

/// High-contrast accessibility palette.
pub const HIGH_CONTRAST_PALETTE: UiPalette = UiPalette {
    primary_bg: Rgb::hex(0x000000),
    sidebar_bg: Rgb::hex(0x000000),
    secondary_surface: Rgb::hex(0x000000),
    elevated_surface: Rgb::hex(0x0A0A0A),
    hover_bg: Rgb::hex(0x1F1F1F),
    active_tab_bg: Rgb::hex(0x262626),
    primary_text: Rgb::hex(0xFFFFFF),
    secondary_text: Rgb::hex(0xE5E5E5),
    muted_text: Rgb::hex(0xD4D4D8),
    subtle_border: Rgb::hex(0xFFFFFF),
    focus_indicator: Rgb::hex(0xFFFF00),
};

impl UiPalette {
    /// Return the built-in palette for `appearance` with an optional accent
    /// color adjusted to preserve clear focus visibility.
    #[must_use]
    pub fn for_appearance(appearance: ResolvedAppearance, accent: Option<Rgb>) -> Self {
        let mut palette = match appearance {
            ResolvedAppearance::OledBlack => OLED_BLACK_PALETTE,
            ResolvedAppearance::Dark => DARK_PALETTE,
            ResolvedAppearance::Light => LIGHT_PALETTE,
            ResolvedAppearance::HighContrast => HIGH_CONTRAST_PALETTE,
        };
        if let Some(desired) = accent {
            if appearance != ResolvedAppearance::HighContrast {
                palette.focus_indicator = ensure_focus_contrast(desired, palette.primary_bg);
            }
        }
        palette
    }
}

fn ensure_focus_contrast(desired: Rgb, bg: Rgb) -> Rgb {
    if desired.contrast(bg) >= 3.0 {
        return desired;
    }
    let target = if bg.luminance() < 0.2 {
        Rgb::hex(0xFFFFFF)
    } else {
        Rgb::hex(0x000000)
    };
    for step in 1..=20 {
        let t = f64::from(step) / 20.0;
        let blend =
            |a: u8, b: u8| -> u8 { (f64::from(a) * (1.0 - t) + f64::from(b) * t).round() as u8 };
        let candidate = Rgb {
            r: blend(desired.r, target.r),
            g: blend(desired.g, target.g),
            b: blend(desired.b, target.b),
        };
        if candidate.contrast(bg) >= 3.0 {
            return candidate;
        }
    }
    target
}

/// Every browser interface surface required to stay theme-consistent
/// (`docs/UI_UX_SPEC.md` §3).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum BrowserSurface {
    /// Left vertical sidebar.
    Sidebar,
    /// Essential and open tabs.
    Tabs,
    /// Top navigation toolbar.
    Toolbar,
    /// Centered address bar.
    AddressBar,
    /// Context menus.
    ContextMenus,
    /// In-viewport Settings page.
    Settings,
    /// Minimalist new-tab page.
    NewTabPage,
    /// Split view dividers and pane chrome.
    SplitView,
    /// Hover tooltips.
    Tooltips,
    /// Browser dialogs.
    Dialogs,
    /// Floating panels (tab preview, suggestions, compact overlays).
    FloatingPanels,
}

impl BrowserSurface {
    /// All 11 browser surfaces audited for theme consistency.
    pub const ALL: [Self; 11] = [
        Self::Sidebar,
        Self::Tabs,
        Self::Toolbar,
        Self::AddressBar,
        Self::ContextMenus,
        Self::Settings,
        Self::NewTabPage,
        Self::SplitView,
        Self::Tooltips,
        Self::Dialogs,
        Self::FloatingPanels,
    ];
}

/// Accent usage policy: accents are reserved for small interactive indicators,
/// never large background fills (`docs/UI_UX_SPEC.md` §3).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccentUsage {
    /// Keyboard focus ring.
    KeyboardFocus,
    /// Selected workspace indicator.
    SelectedWorkspaceIndicator,
    /// Active toggle or indicator dot.
    ActiveStateIndicator,
    /// Prohibited: large surface background fill.
    LargeBackgroundFill,
}

impl AccentUsage {
    /// Whether this accent usage is permitted by the design specification.
    #[must_use]
    pub const fn is_allowed(self) -> bool {
        !matches!(self, Self::LargeBackgroundFill)
    }
}

/// Strict 4 px spacing scale (`docs/UI_UX_SPEC.md` §15).
pub mod spacing {
    /// Small internal spacing (4 px).
    pub const XS: u32 = 4;
    /// Closely related elements (8 px).
    pub const SM: u32 = 8;
    /// Standard component spacing (12 px).
    pub const MD: u32 = 12;
    /// Section spacing (16 px).
    pub const LG: u32 = 16;
    /// Larger section separation (24 px).
    pub const XL: u32 = 24;
    /// Major layout separation (32 px).
    pub const XXL: u32 = 32;

    /// All canonical spacing steps in ascending order.
    pub const SCALE: [u32; 6] = [XS, SM, MD, LG, XL, XXL];
}

/// Selective corner radii (`docs/UI_UX_SPEC.md` §6, §15).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UiRadii {
    /// Compact buttons (6 px).
    pub button_px: u32,
    /// Vertical tab rows (8 px).
    pub tab_px: u32,
    /// Centered address bar (12 px; spec range 10–14 px).
    pub address_bar_px: u32,
    /// Context menus (10 px).
    pub menu_px: u32,
    /// Floating panels and popovers (12 px).
    pub panel_px: u32,
}

impl Default for UiRadii {
    fn default() -> Self {
        Self {
            button_px: 6,
            tab_px: 8,
            address_bar_px: 12,
            menu_px: 10,
            panel_px: 12,
        }
    }
}

/// Disciplined system typography hierarchy (`docs/UI_UX_SPEC.md` §14).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UiTypography {
    /// Preferred cross-platform system font stack.
    pub font_family: &'static str,
    /// Primary body / tab title size in px.
    pub body_px: u32,
    /// Secondary label / metadata size in px.
    pub secondary_px: u32,
    /// Section heading size in px (restrained, never oversized).
    pub section_heading_px: u32,
    /// Settings page title size in px.
    pub page_title_px: u32,
}

impl Default for UiTypography {
    fn default() -> Self {
        Self {
            font_family: "\"Inter\", \"Geist\", -apple-system, BlinkMacSystemFont, \"SF Pro Text\", \"Segoe UI Variable\", system-ui, sans-serif",
            body_px: 13,
            secondary_px: 12,
            section_heading_px: 14,
            page_title_px: 18,
        }
    }
}

/// Single consistent line-icon sizing & stroke contract (`docs/UI_UX_SPEC.md` §14).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UiIconSpec {
    /// Icon family name.
    pub family: &'static str,
    /// Uniform stroke weight in px.
    pub stroke_width: f32,
    /// Toolbar icon size (spec: 16–19 px).
    pub toolbar_px: u32,
    /// Sidebar icon size (spec: 17–20 px).
    pub sidebar_px: u32,
    /// Menu icon size (spec: 16 px).
    pub menu_px: u32,
}

impl Default for UiIconSpec {
    fn default() -> Self {
        Self {
            family: "lucide-line",
            stroke_width: 1.5,
            toolbar_px: 17,
            sidebar_px: 18,
            menu_px: 16,
        }
    }
}

/// Complete resolved UI design theme shared across every browser surface.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UiTheme {
    /// Active appearance mode selection.
    pub mode: AppearanceMode,
    /// Concrete resolved appearance.
    pub resolved: ResolvedAppearance,
    /// Surface and text color palette.
    pub palette: UiPalette,
    /// Typography hierarchy.
    pub typography: UiTypography,
    /// Icon family and sizes.
    pub icons: UiIconSpec,
    /// Selective corner radii.
    pub radii: UiRadii,
    /// Whether animations are suppressed per OS reduced-motion preference.
    pub reduced_motion: bool,
}

impl UiTheme {
    /// Background color assigned to a specific [`BrowserSurface`], ensuring
    /// every surface draws exclusively from this theme's palette.
    #[must_use]
    pub const fn surface_background(&self, surface: BrowserSurface) -> Rgb {
        match surface {
            BrowserSurface::NewTabPage | BrowserSurface::Settings | BrowserSurface::SplitView => {
                self.palette.primary_bg
            }
            BrowserSurface::Sidebar | BrowserSurface::Tabs => self.palette.sidebar_bg,
            BrowserSurface::Toolbar | BrowserSurface::AddressBar => self.palette.secondary_surface,
            BrowserSurface::ContextMenus
            | BrowserSurface::Tooltips
            | BrowserSurface::Dialogs
            | BrowserSurface::FloatingPanels => self.palette.elevated_surface,
        }
    }

    /// Verify every browser surface resolves cleanly from this theme and that
    /// primary text meets WCAG AA (4.5:1) against every surface background.
    #[must_use]
    pub fn consistency_violations(&self) -> Vec<String> {
        let mut issues = Vec::new();
        for surface in BrowserSurface::ALL {
            let bg = self.surface_background(surface);
            let ratio = self.palette.primary_text.contrast(bg);
            if ratio < 4.5 {
                issues.push(format!(
                    "{surface:?} primary text contrast {ratio:.2}:1 below 4.5:1"
                ));
            }
            if bg == self.palette.focus_indicator {
                issues.push(format!(
                    "{surface:?} uses accent focus color as a background fill"
                ));
            }
        }
        issues
    }
}

/// Transition metadata returned when live OS or manual theme changes occur.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ThemeTransition {
    /// Previous resolved appearance.
    pub from: ResolvedAppearance,
    /// New resolved appearance.
    pub to: ResolvedAppearance,
    /// Color cross-fade duration in ms (`0` when `reduced_motion` is true).
    pub duration_ms: u32,
    /// Theme switches must never cause layout shifts.
    pub causes_layout_shift: bool,
    /// Theme switches must never require a browser restart.
    pub requires_restart: bool,
}

/// Live system-aware theme controller (`tokens.system_theme`).
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeController {
    mode: AppearanceMode,
    os_dark: bool,
    os_high_contrast: bool,
    os_accent: Option<Rgb>,
    custom_accent: Option<Rgb>,
    reduced_motion: bool,
    current: UiTheme,
}

impl Default for ThemeController {
    fn default() -> Self {
        Self::new(false, false, None, false)
    }
}

impl ThemeController {
    /// Construct a controller defaulting to [`AppearanceMode::FollowSystem`].
    #[must_use]
    pub fn new(
        os_dark: bool,
        os_high_contrast: bool,
        os_accent: Option<Rgb>,
        reduced_motion: bool,
    ) -> Self {
        let mode = AppearanceMode::FollowSystem;
        let resolved = mode.resolve(os_dark, os_high_contrast);
        let palette = UiPalette::for_appearance(resolved, os_accent);
        let current = UiTheme {
            mode,
            resolved,
            palette,
            typography: UiTypography::default(),
            icons: UiIconSpec::default(),
            radii: UiRadii::default(),
            reduced_motion,
        };
        Self {
            mode,
            os_dark,
            os_high_contrast,
            os_accent,
            custom_accent: None,
            reduced_motion,
            current,
        }
    }

    /// Currently active [`UiTheme`].
    #[must_use]
    pub const fn theme(&self) -> &UiTheme {
        &self.current
    }

    /// Manually select an [`AppearanceMode`]. Selecting [`AppearanceMode::FollowSystem`]
    /// immediately resumes following the OS preference.
    pub fn set_mode(&mut self, mode: AppearanceMode) -> Option<ThemeTransition> {
        self.mode = mode;
        self.recompute()
    }

    /// Set or clear an optional user accent override (falls back to OS accent
    /// when `None`).
    pub fn set_custom_accent(&mut self, accent: Option<Rgb>) {
        self.custom_accent = accent;
        let _ = self.recompute();
    }

    /// Handle a live OS appearance signal change without restarting the browser.
    pub fn on_os_appearance_change(
        &mut self,
        os_dark: bool,
        os_high_contrast: bool,
        os_accent: Option<Rgb>,
        reduced_motion: bool,
    ) -> Option<ThemeTransition> {
        self.os_dark = os_dark;
        self.os_high_contrast = os_high_contrast;
        self.os_accent = os_accent;
        self.reduced_motion = reduced_motion;
        self.recompute()
    }

    fn recompute(&mut self) -> Option<ThemeTransition> {
        let prev = self.current.resolved;
        let next = self.mode.resolve(self.os_dark, self.os_high_contrast);
        let effective_accent = self.custom_accent.or(self.os_accent);
        self.current = UiTheme {
            mode: self.mode,
            resolved: next,
            palette: UiPalette::for_appearance(next, effective_accent),
            typography: self.current.typography,
            icons: self.current.icons,
            radii: self.current.radii,
            reduced_motion: self.reduced_motion,
        };
        if prev != next {
            Some(ThemeTransition {
                from: prev,
                to: next,
                duration_ms: if self.reduced_motion { 0 } else { 150 },
                causes_layout_shift: false,
                requires_restart: false,
            })
        } else {
            None
        }
    }
}
