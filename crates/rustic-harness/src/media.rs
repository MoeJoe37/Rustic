//! Media playback controls, Picture-in-Picture (PiP), and autoplay policy
//! (`features.media`).

use std::collections::BTreeMap;

/// Default and per-site autoplay policy.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AutoplayPolicy {
    /// Allow autoplay unconditionally.
    Allow,
    /// Allow muted autoplay; audible autoplay requires user activation or
    /// per-site permission (default modern browser behavior).
    #[default]
    AllowMuted,
    /// Block all autoplay without explicit user activation.
    BlockAll,
}

/// Evaluates whether a media element may begin playback automatically.
#[derive(Clone, Debug, Default)]
pub struct AutoplayEvaluator {
    default_policy: AutoplayPolicy,
    site_overrides: BTreeMap<String, AutoplayPolicy>,
}

impl AutoplayEvaluator {
    /// Create an evaluator with `default_policy`.
    pub fn new(default_policy: AutoplayPolicy) -> Self {
        Self {
            default_policy,
            site_overrides: BTreeMap::new(),
        }
    }

    /// Set a per-origin autoplay override.
    pub fn set_site_override(&mut self, origin: &str, policy: AutoplayPolicy) {
        self.site_overrides
            .insert(origin.to_ascii_lowercase(), policy);
    }

    /// Remove a per-origin override.
    pub fn clear_site_override(&mut self, origin: &str) {
        self.site_overrides.remove(&origin.to_ascii_lowercase());
    }

    /// Effective policy for `origin`.
    pub fn effective_policy(&self, origin: &str) -> AutoplayPolicy {
        self.site_overrides
            .get(&origin.to_ascii_lowercase())
            .copied()
            .unwrap_or(self.default_policy)
    }

    /// Whether media playback is allowed to start automatically.
    pub fn may_autoplay(&self, origin: &str, muted: bool, has_user_activation: bool) -> bool {
        if has_user_activation {
            return true;
        }
        match self.effective_policy(origin) {
            AutoplayPolicy::Allow => true,
            AutoplayPolicy::AllowMuted => muted,
            AutoplayPolicy::BlockAll => false,
        }
    }
}

/// Interactive state of a `<video>` or `<audio>` element's built-in controls.
#[derive(Clone, Debug, PartialEq)]
pub struct MediaControlsState {
    /// Whether playback is currently active.
    pub playing: bool,
    /// Current playback position in seconds.
    pub current_time_secs: f64,
    /// Total duration in seconds (`0.0` if live/unknown).
    pub duration_secs: f64,
    /// Volume in `0.0..=1.0`.
    pub volume: f64,
    /// Whether audio output is muted.
    pub muted: bool,
    /// Playback speed multiplier (`0.25..=4.0`).
    pub playback_rate: f64,
    /// Whether closed captions / subtitles are enabled.
    pub captions_enabled: bool,
    /// Whether the media element is in fullscreen mode.
    pub fullscreen: bool,
    /// Whether the media element is currently in Picture-in-Picture.
    pub pip_active: bool,
}

impl Default for MediaControlsState {
    fn default() -> Self {
        Self {
            playing: false,
            current_time_secs: 0.0,
            duration_secs: 0.0,
            volume: 1.0,
            muted: false,
            playback_rate: 1.0,
            captions_enabled: false,
            fullscreen: false,
            pip_active: false,
        }
    }
}

/// User commands issued from the media controls overlay or keyboard shortcuts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MediaControlCommand {
    /// Toggle play / pause.
    TogglePlay,
    /// Seek to an absolute timestamp in seconds.
    SeekTo(f64),
    /// Seek relative to current position (e.g. `-5.0` or `+10.0`).
    SeekDelta(f64),
    /// Set volume (`0.0..=1.0`).
    SetVolume(f64),
    /// Toggle muted state.
    ToggleMute,
    /// Set playback speed (`0.25..=4.0`).
    SetPlaybackRate(f64),
    /// Toggle captions/subtitles.
    ToggleCaptions,
    /// Toggle fullscreen mode.
    ToggleFullscreen,
    /// Toggle Picture-in-Picture.
    TogglePip,
}

impl MediaControlsState {
    /// Apply a user control command with strict numeric clamping.
    pub fn apply(&mut self, cmd: MediaControlCommand) {
        match cmd {
            MediaControlCommand::TogglePlay => self.playing = !self.playing,
            MediaControlCommand::SeekTo(secs) if secs.is_finite() => {
                self.current_time_secs = if self.duration_secs > 0.0 {
                    secs.clamp(0.0, self.duration_secs)
                } else {
                    secs.max(0.0)
                };
            }
            MediaControlCommand::SeekDelta(delta) if delta.is_finite() => {
                let target = self.current_time_secs + delta;
                self.current_time_secs = if self.duration_secs > 0.0 {
                    target.clamp(0.0, self.duration_secs)
                } else {
                    target.max(0.0)
                };
            }
            MediaControlCommand::SetVolume(vol) if vol.is_finite() => {
                self.volume = vol.clamp(0.0, 1.0);
                if self.volume > 0.0 {
                    self.muted = false;
                }
            }
            MediaControlCommand::ToggleMute => self.muted = !self.muted,
            MediaControlCommand::SetPlaybackRate(rate) if rate.is_finite() => {
                self.playback_rate = rate.clamp(0.25, 4.0);
            }
            MediaControlCommand::ToggleCaptions => self.captions_enabled = !self.captions_enabled,
            MediaControlCommand::ToggleFullscreen => self.fullscreen = !self.fullscreen,
            MediaControlCommand::TogglePip => self.pip_active = !self.pip_active,
            _ => {}
        }
    }

    /// Format `current / duration` for the controls HUD (e.g. `"01:05 / 04:20"`).
    pub fn formatted_time(&self) -> String {
        format!(
            "{} / {}",
            format_mm_ss(self.current_time_secs),
            format_mm_ss(self.duration_secs)
        )
    }
}

/// Active floating Picture-in-Picture window state.
#[derive(Clone, Debug, PartialEq)]
pub struct PipWindow {
    /// Owning tab ID.
    pub tab_id: u64,
    /// Owning media element ID.
    pub media_id: u64,
    /// Window X coordinate (clamped to work area).
    pub x: u32,
    /// Window Y coordinate (clamped to work area).
    pub y: u32,
    /// Window width in logical pixels (`240..=640`).
    pub width: u32,
    /// Window height in logical pixels (aspect-preserving).
    pub height: u32,
}

/// Manages the single active Picture-in-Picture window per browser session.
#[derive(Clone, Debug, Default)]
pub struct PipController {
    active: Option<PipWindow>,
}

impl PipController {
    /// Create a controller with no active PiP window.
    pub fn new() -> Self {
        Self::default()
    }

    /// Currently active PiP window, if any.
    pub fn active(&self) -> Option<&PipWindow> {
        self.active.as_ref()
    }

    /// Enter Picture-in-Picture for `(tab_id, media_id)`, replacing any prior
    /// PiP session and clamping window bounds inside `(work_w, work_h)`.
    pub fn enter(
        &mut self,
        tab_id: u64,
        media_id: u64,
        aspect_ratio: f64,
        work_w: u32,
        work_h: u32,
    ) -> &PipWindow {
        let ratio = if aspect_ratio.is_finite() && aspect_ratio > 0.25 && aspect_ratio < 4.0 {
            aspect_ratio
        } else {
            16.0 / 9.0
        };
        let width = 400u32.min(work_w.saturating_sub(32)).max(240.min(work_w));
        let height = ((f64::from(width) / ratio).round() as u32)
            .min(work_h.saturating_sub(32))
            .max(135.min(work_h));
        let x = work_w.saturating_sub(width + 16);
        let y = work_h.saturating_sub(height + 16);
        self.active = Some(PipWindow {
            tab_id,
            media_id,
            x,
            y,
            width,
            height,
        });
        self.active.as_ref().expect("just set")
    }

    /// Exit Picture-in-Picture.
    pub fn exit(&mut self) -> Option<PipWindow> {
        self.active.take()
    }
}

fn format_mm_ss(secs: f64) -> String {
    let total = secs.max(0.0).floor() as u64;
    let mins = total / 60;
    let rem = total % 60;
    format!("{mins:02}:{rem:02}")
}
