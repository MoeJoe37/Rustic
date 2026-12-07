//! Operating-system light/dark/high-contrast theme and accent colour
//! integration (`ui.os_theme`).
//!
//! Translates desktop appearance signals from Linux (XDG Desktop Portal
//! `org.freedesktop.appearance` / `GTK_THEME`), macOS (`AppleInterfaceStyle` /
//! `AppleAccentColor`) and Windows (`AppsUseLightTheme` / DWM `AccentColor`)
//! into WCAG-checked Rustic [`Theme`] instances.

use crate::tokens::{Rgb, Theme, ThemeName};

/// High-level appearance mode reported by the host operating system.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OsThemeAppearance {
    /// Light interface.
    #[default]
    Light,
    /// Dark interface.
    Dark,
    /// High-contrast / increased-contrast interface.
    HighContrast,
}

/// Complete operating-system appearance preference snapshot.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct OsThemePreference {
    /// Light, dark or high-contrast mode.
    pub appearance: OsThemeAppearance,
    /// Optional OS accent colour.
    pub accent: Option<Rgb>,
    /// Whether the user requested reduced motion.
    pub prefers_reduced_motion: bool,
}

/// Resolve an [`OsThemePreference`] into a WCAG-verified [`Theme`].
#[must_use]
pub fn resolve_theme(pref: &OsThemePreference) -> Theme {
    let base = Theme::get(match pref.appearance {
        OsThemeAppearance::Light => ThemeName::Light,
        OsThemeAppearance::Dark => ThemeName::Dark,
        OsThemeAppearance::HighContrast => ThemeName::HighContrast,
    });
    match pref.accent {
        Some(accent) => base.with_accent(accent),
        None => base,
    }
}

/// Parse XDG Desktop Portal `org.freedesktop.appearance` settings.
///
/// - `color_scheme`: `0` = no preference, `1` = prefer dark, `2` = prefer light.
/// - `accent_rgb`: optional `(r, g, b)` channels in `0.0..=1.0`.
/// - `high_contrast`: `org.freedesktop.appearance.contrast == 1`.
#[must_use]
pub fn parse_freedesktop_portal(
    color_scheme: u32,
    accent_rgb: Option<(f64, f64, f64)>,
    high_contrast: bool,
    reduced_motion: bool,
) -> OsThemePreference {
    let appearance = if high_contrast {
        OsThemeAppearance::HighContrast
    } else if color_scheme == 1 {
        OsThemeAppearance::Dark
    } else {
        OsThemeAppearance::Light
    };
    let accent = accent_rgb.map(|(r, g, b)| Rgb {
        r: (r.clamp(0.0, 1.0) * 255.0).round() as u8,
        g: (g.clamp(0.0, 1.0) * 255.0).round() as u8,
        b: (b.clamp(0.0, 1.0) * 255.0).round() as u8,
    });
    OsThemePreference {
        appearance,
        accent,
        prefers_reduced_motion: reduced_motion,
    }
}

/// Parse macOS user defaults (`AppleInterfaceStyle`, `AppleAccentColor`,
/// `increaseContrast`, `reduceMotion`).
#[must_use]
pub fn parse_macos_defaults(
    interface_style: Option<&str>,
    accent_index: Option<i32>,
    increase_contrast: bool,
    reduce_motion: bool,
) -> OsThemePreference {
    let appearance = if increase_contrast {
        OsThemeAppearance::HighContrast
    } else if interface_style.is_some_and(|s| s.trim().eq_ignore_ascii_case("dark")) {
        OsThemeAppearance::Dark
    } else {
        OsThemeAppearance::Light
    };
    // Standard macOS accent palette values.
    let accent = accent_index.and_then(|idx| match idx {
        -1 => Some(Rgb::hex(0x6E6E73)), // Graphite
        0 => Some(Rgb::hex(0xD9383A)),  // Red
        1 => Some(Rgb::hex(0xD96B27)),  // Orange
        2 => Some(Rgb::hex(0xC99700)),  // Yellow
        3 => Some(Rgb::hex(0x2E8B57)),  // Green
        4 => Some(Rgb::hex(0x0066CC)),  // Blue
        5 => Some(Rgb::hex(0x7A3EB1)),  // Purple
        6 => Some(Rgb::hex(0xC93B76)),  // Pink
        _ => None,
    });
    OsThemePreference {
        appearance,
        accent,
        prefers_reduced_motion: reduce_motion,
    }
}

/// Parse Windows registry values:
/// - `apps_use_light_theme`: `HKCU\...\Personalize\AppsUseLightTheme` (`0` = dark, `1` = light)
/// - `dwm_accent_abgr`: `HKCU\Software\Microsoft\Windows\DWM\AccentColor` (`0xAABBGGRR`)
/// - `high_contrast`: Windows High Contrast mode enabled
#[must_use]
pub fn parse_windows_registry(
    apps_use_light_theme: u32,
    dwm_accent_abgr: Option<u32>,
    high_contrast: bool,
    reduced_motion: bool,
) -> OsThemePreference {
    let appearance = if high_contrast {
        OsThemeAppearance::HighContrast
    } else if apps_use_light_theme == 0 {
        OsThemeAppearance::Dark
    } else {
        OsThemeAppearance::Light
    };
    let accent = dwm_accent_abgr.map(|abgr| Rgb {
        r: (abgr & 0xFF) as u8,
        g: ((abgr >> 8) & 0xFF) as u8,
        b: ((abgr >> 16) & 0xFF) as u8,
    });
    OsThemePreference {
        appearance,
        accent,
        prefers_reduced_motion: reduced_motion,
    }
}

/// Detect theme preferences from standard environment variables (`RUSTIC_THEME`,
/// `RUSTIC_ACCENT`, `GTK_THEME`, `PREFERS_REDUCED_MOTION`) without spawning
/// external processes.
#[must_use]
pub fn detect_from_env() -> OsThemePreference {
    let theme_hint = std::env::var("RUSTIC_THEME")
        .ok()
        .or_else(|| std::env::var("GTK_THEME").ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let appearance = if theme_hint.contains("high-contrast") || theme_hint.contains("highcontrast")
    {
        OsThemeAppearance::HighContrast
    } else if theme_hint.contains("dark") {
        OsThemeAppearance::Dark
    } else {
        OsThemeAppearance::Light
    };
    let accent = std::env::var("RUSTIC_ACCENT")
        .ok()
        .and_then(|s| parse_hex_rgb(&s));
    let prefers_reduced_motion = std::env::var("PREFERS_REDUCED_MOTION")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("reduce"));
    OsThemePreference {
        appearance,
        accent,
        prefers_reduced_motion,
    }
}

/// Parse a `#RRGGBB` or `RRGGBB` hex string into [`Rgb`].
#[must_use]
pub fn parse_hex_rgb(input: &str) -> Option<Rgb> {
    let hex = input.trim().strip_prefix('#').unwrap_or(input.trim());
    if hex.len() != 6 {
        return None;
    }
    let val = u32::from_str_radix(hex, 16).ok()?;
    Some(Rgb::hex(val))
}
