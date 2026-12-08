//! Design tokens for the trusted browser UI (HARNESS.md §4).
//!
//! The strip, prompts, panels and internal pages are drawn from these
//! values and nothing else, so a theme is one table and its accessibility
//! is checked in one place. Colors are named by role, never by hue: code
//! asks for [`Role::InkMuted`], not "grey".
//!
//! The identity is "verdigris on mineral": cool grey-green surfaces and a
//! patina accent, the colour rust's metal turns when it is cared for. Rust
//! orange is deliberately absent from the chrome; warm red is reserved for
//! danger so it keeps its meaning.
//!
//! Every theme must pass [`Theme::violations`]: text roles at least 4.5:1
//! against every surface (7:1 in the high-contrast theme), and non-text
//! roles (the boundary under the strip, focus rings) at least 3:1, per
//! WCAG 2.2 1.4.3, 1.4.6 and 1.4.11.

use std::fmt;

/// An opaque sRGB colour.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Rgb {
    /// Red, 0–255.
    pub r: u8,
    /// Green, 0–255.
    pub g: u8,
    /// Blue, 0–255.
    pub b: u8,
}

impl Rgb {
    /// A colour from a `0xRRGGBB` literal.
    pub const fn hex(value: u32) -> Self {
        Self {
            r: ((value >> 16) & 0xff) as u8,
            g: ((value >> 8) & 0xff) as u8,
            b: (value & 0xff) as u8,
        }
    }

    /// WCAG 2.x relative luminance, 0 (black) to 1 (white).
    pub fn luminance(self) -> f64 {
        fn channel(value: u8) -> f64 {
            let c = f64::from(value) / 255.0;
            if c <= 0.040_45 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * channel(self.r) + 0.7152 * channel(self.g) + 0.0722 * channel(self.b)
    }

    /// WCAG contrast ratio with another colour, 1 to 21.
    pub fn contrast(self, other: Self) -> f64 {
        let (a, b) = (self.luminance(), other.luminance());
        let (light, dark) = if a >= b { (a, b) } else { (b, a) };
        (light + 0.05) / (dark + 0.05)
    }
}

impl fmt::Display for Rgb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }
}

/// What a colour is for.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Role {
    /// The strip and panel background.
    Surface,
    /// The active tab, menus, prompts and the address field.
    Raised,
    /// Inactive tabs and wells.
    Sunken,
    /// Primary text and icons.
    Ink,
    /// Secondary text: the path after the host, inactive tab titles.
    InkMuted,
    /// The patina accent: the active tab's mark, primary buttons, links.
    Accent,
    /// Text and icons drawn on [`Role::Accent`].
    AccentInk,
    /// The line between the trusted strip and page content.
    Boundary,
    /// Keyboard focus rings.
    Focus,
    /// "Not secure", dangerous downloads, destructive actions.
    Danger,
    /// Mixed content, prompts that need attention.
    Warning,
}

impl Role {
    /// Every role.
    pub const ALL: [Self; 11] = [
        Self::Surface,
        Self::Raised,
        Self::Sunken,
        Self::Ink,
        Self::InkMuted,
        Self::Accent,
        Self::AccentInk,
        Self::Boundary,
        Self::Focus,
        Self::Danger,
        Self::Warning,
    ];

    /// Backgrounds other roles are drawn on.
    pub const SURFACES: [Self; 3] = [Self::Surface, Self::Raised, Self::Sunken];

    /// Roles used for text, which need text contrast on every surface.
    pub const TEXT: [Self; 5] = [
        Self::Ink,
        Self::InkMuted,
        Self::Accent,
        Self::Danger,
        Self::Warning,
    ];

    /// Roles drawn as lines or rings, which need non-text contrast.
    pub const NON_TEXT: [Self; 2] = [Self::Boundary, Self::Focus];
}

/// Which palette is in use.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ThemeName {
    /// The light palette.
    Light,
    /// The dark palette.
    Dark,
    /// Maximum contrast, for the OS high-contrast / increased-contrast modes.
    HighContrast,
}

impl ThemeName {
    /// Every theme.
    pub const ALL: [Self; 3] = [Self::Light, Self::Dark, Self::HighContrast];

    /// The settings value for this theme.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::HighContrast => "high-contrast",
        }
    }
}

/// The theme the `appearance.theme` setting asks for, given what the OS
/// reports. `system` follows the OS; an OS contrast preference wins over
/// a chosen light or dark theme, because it is an accessibility need.
pub fn resolve(setting: &str, os_dark: bool, os_high_contrast: bool) -> ThemeName {
    if os_high_contrast {
        return ThemeName::HighContrast;
    }
    match setting {
        "light" => ThemeName::Light,
        "dark" => ThemeName::Dark,
        "high-contrast" => ThemeName::HighContrast,
        _ if os_dark => ThemeName::Dark,
        _ => ThemeName::Light,
    }
}

/// A complete palette.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Theme {
    name: ThemeName,
    colors: [Rgb; Role::ALL.len()],
}

const LIGHT: [Rgb; 11] = [
    Rgb::hex(0xF3F5F4),
    Rgb::hex(0xFFFFFF),
    Rgb::hex(0xE3E8E6),
    Rgb::hex(0x1C2124),
    Rgb::hex(0x4F585D),
    Rgb::hex(0x2F6F66),
    Rgb::hex(0xFFFFFF),
    Rgb::hex(0x6B7A75),
    Rgb::hex(0x1D5C8F),
    Rgb::hex(0xB3261E),
    Rgb::hex(0x7A4F00),
];

const DARK: [Rgb; 11] = [
    Rgb::hex(0x1B1F21),
    Rgb::hex(0x262B2E),
    Rgb::hex(0x131618),
    Rgb::hex(0xE6EAE8),
    Rgb::hex(0xA6AFAC),
    Rgb::hex(0x73BDB1),
    Rgb::hex(0x0E1A18),
    Rgb::hex(0x7C8A86),
    Rgb::hex(0x8CC4F2),
    Rgb::hex(0xF2B8B5),
    Rgb::hex(0xE8C06A),
];

const HIGH_CONTRAST: [Rgb; 11] = [
    Rgb::hex(0x000000),
    Rgb::hex(0x000000),
    Rgb::hex(0x000000),
    Rgb::hex(0xFFFFFF),
    Rgb::hex(0xD6D6D6),
    Rgb::hex(0x7FE0D2),
    Rgb::hex(0x000000),
    Rgb::hex(0xFFFFFF),
    Rgb::hex(0xFFFF00),
    Rgb::hex(0xFF9C94),
    Rgb::hex(0xFFD75E),
];

/// A contrast pair that is below its threshold.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Violation {
    /// The foreground role.
    pub foreground: Role,
    /// The background role.
    pub background: Role,
    /// The measured ratio.
    pub ratio: f64,
    /// The ratio the pair needs.
    pub required: f64,
}

impl Theme {
    /// A built-in theme.
    pub const fn get(name: ThemeName) -> Self {
        let colors = match name {
            ThemeName::Light => LIGHT,
            ThemeName::Dark => DARK,
            ThemeName::HighContrast => HIGH_CONTRAST,
        };
        Self { name, colors }
    }

    /// Which theme this is.
    pub const fn name(&self) -> ThemeName {
        self.name
    }

    /// The colour for a role.
    pub fn color(&self, role: Role) -> Rgb {
        let index = Role::ALL
            .iter()
            .position(|candidate| *candidate == role)
            .unwrap_or(0);
        self.colors[index]
    }

    /// Text contrast this theme must reach: 7:1 (AAA) for high contrast,
    /// 4.5:1 (AA) otherwise.
    pub const fn text_threshold(&self) -> f64 {
        match self.name {
            ThemeName::HighContrast => 7.0,
            _ => 4.5,
        }
    }

    /// Every pair below its WCAG threshold; empty for a shippable theme.
    pub fn violations(&self) -> Vec<Violation> {
        let mut found = Vec::new();
        for background in Role::SURFACES {
            let pairs = Role::TEXT
                .iter()
                .map(|role| (*role, self.text_threshold()))
                .chain(Role::NON_TEXT.iter().map(|role| (*role, 3.0)));
            for (foreground, required) in pairs {
                let ratio = self.color(foreground).contrast(self.color(background));
                if ratio < required {
                    found.push(Violation {
                        foreground,
                        background,
                        ratio,
                        required,
                    });
                }
            }
        }
        let ratio = self
            .color(Role::AccentInk)
            .contrast(self.color(Role::Accent));
        if ratio < self.text_threshold() {
            found.push(Violation {
                foreground: Role::AccentInk,
                background: Role::Accent,
                ratio,
                required: self.text_threshold(),
            });
        }
        found
    }

    /// Derive a theme with an OS accent colour, automatically adjusting
    /// brightness and [`Role::AccentInk`] if needed so every WCAG contrast
    /// pair in [`Theme::violations`] stays satisfied.
    #[must_use]
    pub fn with_accent(self, desired: Rgb) -> Self {
        let accent_idx = Role::ALL
            .iter()
            .position(|r| *r == Role::Accent)
            .unwrap_or(5);
        let ink_idx = Role::ALL
            .iter()
            .position(|r| *r == Role::AccentInk)
            .unwrap_or(6);
        let focus_idx = Role::ALL
            .iter()
            .position(|r| *r == Role::Focus)
            .unwrap_or(8);

        let try_candidate = |accent: Rgb| -> Option<Self> {
            for ink in [Rgb::hex(0xFFFFFF), Rgb::hex(0x000000)] {
                let mut candidate = self;
                candidate.colors[accent_idx] = accent;
                candidate.colors[ink_idx] = ink;
                candidate.colors[focus_idx] = accent;
                if candidate.violations().is_empty() {
                    return Some(candidate);
                }
            }
            None
        };

        if let Some(exact) = try_candidate(desired) {
            return exact;
        }

        // Blend step-by-step toward dark (for light themes) or bright (for dark/HC)
        // to preserve hue while meeting WCAG contrast.
        let targets = match self.name {
            ThemeName::Light => [Rgb::hex(0x000000), Rgb::hex(0xFFFFFF)],
            ThemeName::Dark | ThemeName::HighContrast => [Rgb::hex(0xFFFFFF), Rgb::hex(0x000000)],
        };
        for target in targets {
            for step in 1..=20 {
                let t = f64::from(step) / 20.0;
                let blend = |a: u8, b: u8| -> u8 {
                    (f64::from(a) * (1.0 - t) + f64::from(b) * t).round() as u8
                };
                let candidate_rgb = Rgb {
                    r: blend(desired.r, target.r),
                    g: blend(desired.g, target.g),
                    b: blend(desired.b, target.b),
                };
                if let Some(valid) = try_candidate(candidate_rgb) {
                    return valid;
                }
            }
        }
        self
    }
}

/// Sizes in CSS pixels at 100% UI scale. All are multiples of `GRID`.
pub mod metrics {
    /// The spacing grid every size and gap snaps to.
    pub const GRID: u32 = 4;
    /// Tab row height.
    pub const TAB_ROW: u32 = 36;
    /// Toolbar row height (back, forward, reload, address, actions).
    pub const TOOLBAR_ROW: u32 = 40;
    /// The address field's height inside the toolbar.
    pub const ADDRESS_HEIGHT: u32 = 32;
    /// Find bar height.
    pub const FIND_ROW: u32 = 36;
    /// Toolbar button hit target (square).
    pub const BUTTON: u32 = 32;
    /// The smallest hit target anywhere in the chrome (WCAG 2.5.8 asks 24).
    pub const MIN_TARGET: u32 = 24;
    /// The narrowest a tab may get before the strip scrolls.
    pub const TAB_MIN_WIDTH: u32 = 72;
    /// The widest a tab gets.
    pub const TAB_MAX_WIDTH: u32 = 240;
    /// A pinned tab: icon only.
    pub const TAB_PINNED_WIDTH: u32 = 40;
    /// The boundary line under the strip.
    pub const BOUNDARY: u32 = 1;
    /// Focus ring width and its offset from the control.
    pub const FOCUS_RING: u32 = 2;
    /// Side panel default width.
    pub const SIDE_PANEL: u32 = 320;
    /// Corner radius for controls (buttons, fields).
    pub const RADIUS_CONTROL: u32 = 8;
    /// Corner radius for surfaces that float (menus, prompts).
    pub const RADIUS_FLOAT: u32 = 12;
    /// Body text size of the chrome.
    pub const TEXT: u32 = 13;
    /// Small text (tab titles in a crowded strip, badges).
    pub const TEXT_SMALL: u32 = 12;
    /// Headings on internal pages.
    pub const TEXT_HEADING: u32 = 20;

    /// Every size that must sit on the grid.
    pub const ON_GRID: [u32; 12] = [
        TAB_ROW,
        TOOLBAR_ROW,
        ADDRESS_HEIGHT,
        FIND_ROW,
        BUTTON,
        MIN_TARGET,
        TAB_MIN_WIDTH,
        TAB_MAX_WIDTH,
        TAB_PINNED_WIDTH,
        SIDE_PANEL,
        RADIUS_CONTROL,
        RADIUS_FLOAT,
    ];

    /// Height of the whole trusted strip above the page.
    pub const fn strip_height(find_open: bool) -> u32 {
        TAB_ROW + TOOLBAR_ROW + BOUNDARY + if find_open { FIND_ROW } else { 0 }
    }
}

/// Motion durations in milliseconds. With reduced motion every one is 0:
/// state changes are instant, never animated.
pub fn duration_ms(base: u32, reduced_motion: bool) -> u32 {
    if reduced_motion { 0 } else { base }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_theme_meets_its_contrast_thresholds() {
        for name in ThemeName::ALL {
            let theme = Theme::get(name);
            assert_eq!(theme.violations(), Vec::new(), "{name:?}");
        }
    }

    #[test]
    fn contrast_matches_the_wcag_reference_values() {
        let black = Rgb::hex(0x000000);
        let white = Rgb::hex(0xFFFFFF);
        assert!((black.contrast(white) - 21.0).abs() < 1e-9);
        assert!((white.contrast(white) - 1.0).abs() < 1e-9);
        // #767676 on white is the well-known 4.54:1 AA boundary grey.
        let grey = Rgb::hex(0x767676).contrast(white);
        assert!((grey - 4.54).abs() < 0.01, "{grey}");
        assert_eq!(black.contrast(white), white.contrast(black));
    }

    #[test]
    fn a_failing_pair_is_reported_not_hidden() {
        let mut theme = Theme::get(ThemeName::Light);
        theme.colors[4] = Rgb::hex(0xC0C0C0);
        let found = theme.violations();
        assert!(found.iter().all(|v| v.foreground == Role::InkMuted));
        assert_eq!(found.len(), 3);
    }

    #[test]
    fn os_contrast_preference_wins_and_system_follows_the_os() {
        assert_eq!(resolve("system", true, false), ThemeName::Dark);
        assert_eq!(resolve("system", false, false), ThemeName::Light);
        assert_eq!(resolve("light", true, false), ThemeName::Light);
        assert_eq!(resolve("dark", false, true), ThemeName::HighContrast);
        assert_eq!(resolve("bogus", false, false), ThemeName::Light);
    }

    #[test]
    fn metrics_sit_on_the_grid_and_targets_are_large_enough() {
        for value in metrics::ON_GRID {
            assert_eq!(value % metrics::GRID, 0, "{value}");
        }
        const {
            assert!(metrics::MIN_TARGET >= 24);
            assert!(metrics::BUTTON >= metrics::MIN_TARGET);
            assert!(metrics::ADDRESS_HEIGHT < metrics::TOOLBAR_ROW);
        }
        assert_eq!(metrics::strip_height(false), 77);
        assert_eq!(metrics::strip_height(true), 113);
    }

    #[test]
    fn reduced_motion_removes_every_animation() {
        assert_eq!(duration_ms(150, true), 0);
        assert_eq!(duration_ms(150, false), 150);
    }

    #[test]
    fn colors_print_as_css_hex() {
        assert_eq!(Rgb::hex(0x2F6F66).to_string(), "#2F6F66");
    }
}
