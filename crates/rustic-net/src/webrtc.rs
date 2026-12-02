//! Media capture with trusted permission prompts (`media.capture`) and WebRTC
//! peer connections, SDP/JSEP signaling, ICE, DTLS-SRTP, and SCTP data
//! channels (`media.webrtc`).
//!
//! This module provides:
//! - [`MediaCaptureManager`], [`CapturePermissionPrompt`],
//!   [`MediaStreamTrack`], and [`MediaStream`]: bounded media capture with
//!   secure-context enforcement, explicit browser-chrome permission prompts
//!   (default-deny), display-capture transient user-activation checks, active
//!   capture indicators, and instant origin revocation.
//! - [`SessionDescription`], [`parse_sdp`], and [`format_sdp`]: bounded RFC
//!   4566 / RFC 8829 (JSEP) SDP parser and serializer.
//! - [`IceCandidate`], [`parse_ice_candidate`], [`format_ice_candidate`], and
//!   [`IcePolicy`]: RFC 8445 ICE candidate handling with `IcePolicy::Relay`
//!   anti-IP-leak filtering.
//! - [`DtlsIdentity`] and [`SrtpContext`]: SHA-256 certificate fingerprint
//!   verification (RFC 5764) and AES-128-GCM SRTP protection (RFC 3711 / RFC
//!   7714) via `ring`, with HKDF-SHA256 key derivation and a 64-packet sliding
//!   replay window.
//! - [`RtcPeerConnection`], [`RtcDataChannel`], [`SctpChunk`], and
//!   [`RtcPeerPair`]: JSEP signaling state machine, bounded SCTP data-channel
//!   framing, and end-to-end loopback connection harness.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ring::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::digest::{SHA256, digest};
use ring::hkdf::{HKDF_SHA256, KeyType, Salt};
use ring::rand::{SecureRandom, SystemRandom};
use rustic_url::Origin;

use crate::mixed_content::is_secure_context;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Minimum length of an RTP fixed header in bytes (RFC 3550 §5.1).
pub const RTP_FIXED_HEADER_LEN: usize = 12;
/// Length of an AES-128-GCM authentication tag in bytes (RFC 7714 §5).
pub const SRTP_GCM_TAG_LEN: usize = 16;
/// Length of a SHA-256 DTLS certificate fingerprint in bytes.
pub const FINGERPRINT_LEN: usize = 32;
/// Minimum ICE `ice-ufrag` length per RFC 8445 §5.4.
pub const MIN_ICE_UFRAG_LEN: usize = 4;
/// Minimum ICE `ice-pwd` length per RFC 8445 §5.4.
pub const MIN_ICE_PWD_LEN: usize = 22;

const SCTP_CHUNK_TYPE_DATA: u8 = 0x00;
const SCTP_CHUNK_TYPE_SACK: u8 = 0x03;
const SCTP_DATA_FLAG_UNORDERED: u8 = 0x04;
const SCTP_DATA_HEADER_LEN: usize = 12;
const SCTP_SACK_LEN: usize = 10;

static NEXT_TRACK_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_STREAM_ID: AtomicU64 = AtomicU64::new(1);

fn next_track_id() -> String {
    let id = NEXT_TRACK_ID.fetch_add(1, Ordering::Relaxed);
    format!("track-{id}")
}

fn next_stream_id() -> String {
    let id = NEXT_STREAM_ID.fetch_add(1, Ordering::Relaxed);
    format!("stream-{id}")
}

// ===========================================================================
// Part 1: Media Capture with Trusted Permission Prompts (`media.capture`)
// ===========================================================================

/// Kind of media captured by a [`MediaStreamTrack`].
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum CaptureKind {
    /// Microphone audio capture (`getUserMedia({ audio: true })`).
    Audio,
    /// Camera video capture (`getUserMedia({ video: true })`).
    Video,
    /// Screen, window, or tab capture (`getDisplayMedia(...)`).
    Display,
}

impl CaptureKind {
    /// Lowercase W3C track kind label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Display => "display",
        }
    }
}

/// Bounded numeric constraint range for [`MediaTrackConstraints`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NumericRange {
    /// Inclusive lower bound.
    pub min: Option<u32>,
    /// Preferred target value.
    pub ideal: Option<u32>,
    /// Inclusive upper bound.
    pub max: Option<u32>,
}

impl NumericRange {
    /// Validate that bounds are positive and `min <= ideal <= max` when set.
    pub fn validate(&self, hard_max: u32) -> Result<(), CaptureError> {
        if let Some(min) = self.min {
            if min == 0 || min > hard_max {
                return Err(CaptureError::OverconstrainedError(
                    "constraint min is out of supported range",
                ));
            }
        }
        if let Some(max) = self.max {
            if max == 0 || max > hard_max {
                return Err(CaptureError::OverconstrainedError(
                    "constraint max is out of supported range",
                ));
            }
        }
        if let Some(ideal) = self.ideal {
            if ideal == 0 || ideal > hard_max {
                return Err(CaptureError::OverconstrainedError(
                    "constraint ideal is out of supported range",
                ));
            }
        }
        if let Some(min) = self.min {
            if let Some(max) = self.max {
                if min > max {
                    return Err(CaptureError::OverconstrainedError(
                        "constraint min exceeds max",
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Constraints requested for a captured [`MediaStreamTrack`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MediaTrackConstraints {
    /// Video or display width in pixels.
    pub width: Option<NumericRange>,
    /// Video or display height in pixels.
    pub height: Option<NumericRange>,
    /// Video or display frame rate in frames per second.
    pub frame_rate: Option<NumericRange>,
    /// Audio sample rate in Hz.
    pub sample_rate: Option<NumericRange>,
}

impl MediaTrackConstraints {
    /// Validate all present constraint ranges against safe hard limits.
    pub fn validate(&self) -> Result<(), CaptureError> {
        if let Some(width) = self.width {
            width.validate(16_384)?;
        }
        if let Some(height) = self.height {
            height.validate(16_384)?;
        }
        if let Some(frame_rate) = self.frame_rate {
            frame_rate.validate(240)?;
        }
        if let Some(sample_rate) = self.sample_rate {
            sample_rate.validate(384_000)?;
        }
        Ok(())
    }
}

/// Request submitted to [`MediaCaptureManager::request_capture`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureRequest {
    /// Requesting document origin.
    pub origin: Origin,
    /// Optional microphone audio constraints.
    pub audio: Option<MediaTrackConstraints>,
    /// Optional camera video constraints.
    pub video: Option<MediaTrackConstraints>,
    /// Optional screen/window/tab display constraints.
    pub display: Option<MediaTrackConstraints>,
    /// Whether the request is backed by transient user activation (required
    /// for [`CaptureKind::Display`]).
    pub user_activation: bool,
}

impl CaptureRequest {
    /// Construct a `getUserMedia` request for audio and/or video.
    pub fn get_user_media(
        origin: Origin,
        audio: Option<MediaTrackConstraints>,
        video: Option<MediaTrackConstraints>,
    ) -> Self {
        Self {
            origin,
            audio,
            video,
            display: None,
            user_activation: false,
        }
    }

    /// Construct a `getDisplayMedia` request requiring transient user
    /// activation.
    pub fn get_display_media(
        origin: Origin,
        display: MediaTrackConstraints,
        user_activation: bool,
    ) -> Self {
        Self {
            origin,
            audio: None,
            video: None,
            display: Some(display),
            user_activation,
        }
    }
}

/// Decision returned by a trusted browser-chrome [`CapturePermissionPrompt`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapturePermissionDecision {
    /// Grant this capture request once without persisting origin approval.
    AllowOnce,
    /// Grant this capture request and remember approval for the origin until
    /// revoked (applies to camera/microphone; display capture always prompts).
    AllowOrigin,
    /// Deny the capture request.
    Deny,
}

/// Trusted browser-chrome permission prompt boundary for media capture.
///
/// Content scripts can never implement or bypass this trait; the host browser
/// chrome supplies the implementation. The default implementation
/// ([`DefaultDenyPrompt`]) denies every request.
pub trait CapturePermissionPrompt {
    /// Prompt the user to allow or deny capture of `kinds` for `origin`.
    fn prompt(&mut self, origin: &Origin, kinds: &[CaptureKind]) -> CapturePermissionDecision;
}

/// Default fail-closed [`CapturePermissionPrompt`] that denies all requests.
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultDenyPrompt;

impl CapturePermissionPrompt for DefaultDenyPrompt {
    fn prompt(&mut self, _origin: &Origin, _kinds: &[CaptureKind]) -> CapturePermissionDecision {
        CapturePermissionDecision::Deny
    }
}

/// Lifecycle state of a [`MediaStreamTrack`] (W3C Media Capture §4.3).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MediaTrackReadyState {
    /// Track is actively producing media.
    Live,
    /// Track has been stopped or revoked and will never become live again.
    Ended,
}

/// A single audio, video, or display track within a [`MediaStream`].
#[derive(Clone, Debug)]
pub struct MediaStreamTrack {
    id: String,
    kind: CaptureKind,
    label: String,
    enabled: bool,
    muted: bool,
    ended: Arc<AtomicBool>,
    origin_revoked: Arc<AtomicBool>,
}

impl MediaStreamTrack {
    /// Create a live standalone track (for local test fixtures or WebRTC).
    pub fn new(kind: CaptureKind, label: impl Into<String>) -> Self {
        Self {
            id: next_track_id(),
            kind,
            label: label.into(),
            enabled: true,
            muted: false,
            ended: Arc::new(AtomicBool::new(false)),
            origin_revoked: Arc::new(AtomicBool::new(false)),
        }
    }

    fn new_managed(
        kind: CaptureKind,
        label: String,
        origin_revoked: Arc<AtomicBool>,
    ) -> (Self, Arc<AtomicBool>) {
        let ended = Arc::new(AtomicBool::new(false));
        let track = Self {
            id: next_track_id(),
            kind,
            label,
            enabled: true,
            muted: false,
            ended: Arc::clone(&ended),
            origin_revoked,
        };
        (track, ended)
    }

    /// Unique track identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Captured media kind.
    pub fn kind(&self) -> CaptureKind {
        self.kind
    }

    /// Human-readable device or surface label.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Whether track output is currently enabled.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Enable or disable track output without ending the track.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Whether the underlying source is currently muted.
    pub fn muted(&self) -> bool {
        self.muted
    }

    /// Update the muted indicator of this track.
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    /// Current ready state (`Live` or `Ended`).
    pub fn ready_state(&self) -> MediaTrackReadyState {
        if self.ended.load(Ordering::SeqCst) || self.origin_revoked.load(Ordering::SeqCst) {
            MediaTrackReadyState::Ended
        } else {
            MediaTrackReadyState::Live
        }
    }

    /// Permanently stop this track.
    pub fn stop(&mut self) {
        self.ended.store(true, Ordering::SeqCst);
    }

    /// Clone this track with a fresh track ID and independent `stop()` state,
    /// while remaining bound to origin revocation.
    pub fn clone_track(&self) -> Self {
        let already_ended = self.ready_state() == MediaTrackReadyState::Ended;
        Self {
            id: next_track_id(),
            kind: self.kind,
            label: self.label.clone(),
            enabled: self.enabled,
            muted: self.muted,
            ended: Arc::new(AtomicBool::new(already_ended)),
            origin_revoked: Arc::clone(&self.origin_revoked),
        }
    }
}

/// A collection of [`MediaStreamTrack`] instances (W3C Media Capture §4.2).
#[derive(Clone, Debug)]
pub struct MediaStream {
    id: String,
    tracks: Vec<MediaStreamTrack>,
}

impl MediaStream {
    /// Create a new [`MediaStream`] containing `tracks`.
    pub fn new(tracks: Vec<MediaStreamTrack>) -> Self {
        Self {
            id: next_stream_id(),
            tracks,
        }
    }

    /// Unique stream identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// All tracks currently attached to this stream.
    pub fn tracks(&self) -> &[MediaStreamTrack] {
        &self.tracks
    }

    /// Mutable access to tracks attached to this stream.
    pub fn tracks_mut(&mut self) -> &mut [MediaStreamTrack] {
        &mut self.tracks
    }

    /// Look up a track by its unique ID.
    pub fn track_by_id(&self, id: &str) -> Option<&MediaStreamTrack> {
        self.tracks.iter().find(|track| track.id() == id)
    }

    /// Add a track if it is not already present and within `max_tracks`.
    pub fn add_track(
        &mut self,
        track: MediaStreamTrack,
        max_tracks: usize,
    ) -> Result<(), CaptureError> {
        if self.tracks.iter().any(|existing| existing.id == track.id) {
            return Ok(());
        }
        if self.tracks.len() >= max_tracks {
            return Err(CaptureError::LimitExceeded(
                "stream track limit would be exceeded",
            ));
        }
        self.tracks.push(track);
        Ok(())
    }

    /// Remove a track by ID, returning it if found.
    pub fn remove_track(&mut self, id: &str) -> Option<MediaStreamTrack> {
        let pos = self.tracks.iter().position(|track| track.id == id)?;
        Some(self.tracks.remove(pos))
    }

    /// Whether at least one track in this stream is still [`MediaTrackReadyState::Live`].
    pub fn active(&self) -> bool {
        self.tracks
            .iter()
            .any(|track| track.ready_state() == MediaTrackReadyState::Live)
    }

    /// Stop every track in this stream.
    pub fn stop_all(&mut self) {
        for track in &mut self.tracks {
            track.stop();
        }
    }
}

/// Active capture indicator exposed to browser chrome (e.g., tab mic/camera/screen badge).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureIndicator {
    /// Capturing origin.
    pub origin: Origin,
    /// Media kind being captured.
    pub kind: CaptureKind,
    /// Number of currently live tracks for `(origin, kind)`.
    pub active_tracks: usize,
}

/// Resource budgets for [`MediaCaptureManager`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CaptureLimits {
    /// Maximum distinct origins tracked simultaneously.
    pub max_origins: usize,
    /// Maximum live tracks per origin.
    pub max_tracks_per_origin: usize,
    /// Maximum live tracks across all origins.
    pub max_total_tracks: usize,
}

impl Default for CaptureLimits {
    fn default() -> Self {
        Self {
            max_origins: 64,
            max_tracks_per_origin: 16,
            max_total_tracks: 128,
        }
    }
}

impl CaptureLimits {
    /// Validate that all capture budgets are non-zero.
    pub fn validate(&self) -> Result<(), CaptureError> {
        if self.max_origins == 0 || self.max_tracks_per_origin == 0 || self.max_total_tracks == 0 {
            return Err(CaptureError::LimitExceeded(
                "capture limits must be non-zero",
            ));
        }
        Ok(())
    }
}

/// Error returned by [`MediaCaptureManager`] and capture constraint validation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CaptureError {
    /// Capture was requested from an insecure origin.
    SecurityError(&'static str),
    /// User denied permission or policy forbade capture.
    NotAllowedError(&'static str),
    /// Request was invalid for the current state (e.g. missing media kind or
    /// display capture without transient user activation).
    InvalidStateError(&'static str),
    /// One or more requested constraints could not be satisfied.
    OverconstrainedError(&'static str),
    /// Capture resource budget would be exceeded.
    LimitExceeded(&'static str),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SecurityError(msg) => write!(f, "SecurityError: {msg}"),
            Self::NotAllowedError(msg) => write!(f, "NotAllowedError: {msg}"),
            Self::InvalidStateError(msg) => write!(f, "InvalidStateError: {msg}"),
            Self::OverconstrainedError(msg) => write!(f, "OverconstrainedError: {msg}"),
            Self::LimitExceeded(msg) => write!(f, "LimitExceeded: {msg}"),
        }
    }
}

impl std::error::Error for CaptureError {}

#[derive(Debug)]
struct OriginCaptureState {
    origin: Origin,
    revoked: Arc<AtomicBool>,
    persistent_grants: BTreeSet<CaptureKind>,
    tracks: Vec<(CaptureKind, Arc<AtomicBool>)>,
}

impl OriginCaptureState {
    fn new(origin: Origin) -> Self {
        Self {
            origin,
            revoked: Arc::new(AtomicBool::new(false)),
            persistent_grants: BTreeSet::new(),
            tracks: Vec::new(),
        }
    }

    fn prune_ended(&mut self) {
        let origin_revoked = self.revoked.load(Ordering::SeqCst);
        self.tracks
            .retain(|(_, ended)| !origin_revoked && !ended.load(Ordering::SeqCst));
    }

    fn live_track_count(&self) -> usize {
        if self.revoked.load(Ordering::SeqCst) {
            return 0;
        }
        self.tracks
            .iter()
            .filter(|(_, ended)| !ended.load(Ordering::SeqCst))
            .count()
    }
}

/// Manages media capture permissions, live tracks, active indicators, and
/// origin revocation.
#[derive(Debug)]
pub struct MediaCaptureManager<P: CapturePermissionPrompt = DefaultDenyPrompt> {
    prompt: P,
    limits: CaptureLimits,
    origins: BTreeMap<String, OriginCaptureState>,
}

impl MediaCaptureManager<DefaultDenyPrompt> {
    /// Construct a manager using [`DefaultDenyPrompt`] (denies all requests).
    pub fn default_deny() -> Self {
        Self {
            prompt: DefaultDenyPrompt,
            limits: CaptureLimits::default(),
            origins: BTreeMap::new(),
        }
    }
}

impl<P: CapturePermissionPrompt> MediaCaptureManager<P> {
    /// Construct a manager with the given trusted [`CapturePermissionPrompt`]
    /// and default [`CaptureLimits`].
    pub fn new(prompt: P) -> Self {
        Self {
            prompt,
            limits: CaptureLimits::default(),
            origins: BTreeMap::new(),
        }
    }

    /// Construct a manager with explicit [`CaptureLimits`].
    pub fn with_limits(prompt: P, limits: CaptureLimits) -> Result<Self, CaptureError> {
        limits.validate()?;
        Ok(Self {
            prompt,
            limits,
            origins: BTreeMap::new(),
        })
    }

    /// Inspect the active capture limits.
    pub fn limits(&self) -> CaptureLimits {
        self.limits
    }

    /// Request media capture for `request`, enforcing secure context,
    /// constraints, transient user activation for display capture, budgets,
    /// and the trusted [`CapturePermissionPrompt`].
    pub fn request_capture(
        &mut self,
        request: &CaptureRequest,
    ) -> Result<MediaStream, CaptureError> {
        if !is_secure_context(&request.origin, None) {
            return Err(CaptureError::SecurityError(
                "media capture requires a secure context (https or localhost)",
            ));
        }

        let mut kinds = Vec::with_capacity(3);
        if let Some(audio) = request.audio {
            audio.validate()?;
            kinds.push(CaptureKind::Audio);
        }
        if let Some(video) = request.video {
            video.validate()?;
            kinds.push(CaptureKind::Video);
        }
        if let Some(display) = request.display {
            display.validate()?;
            if !request.user_activation {
                return Err(CaptureError::InvalidStateError(
                    "display capture requires transient user activation",
                ));
            }
            kinds.push(CaptureKind::Display);
        }

        if kinds.is_empty() {
            return Err(CaptureError::InvalidStateError(
                "capture request must enable at least one media kind",
            ));
        }

        let origin_key = request.origin.serialize();
        let new_track_count = kinds.len();

        // Check budgets before mutating state or prompting.
        let total_live: usize = self
            .origins
            .values()
            .map(OriginCaptureState::live_track_count)
            .sum();
        if total_live.saturating_add(new_track_count) > self.limits.max_total_tracks {
            return Err(CaptureError::LimitExceeded(
                "total live capture track limit exceeded",
            ));
        }

        if let Some(state) = self.origins.get(&origin_key) {
            if state.live_track_count().saturating_add(new_track_count)
                > self.limits.max_tracks_per_origin
            {
                return Err(CaptureError::LimitExceeded(
                    "per-origin live capture track limit exceeded",
                ));
            }
        } else {
            if self.origins.len() >= self.limits.max_origins {
                return Err(CaptureError::LimitExceeded(
                    "tracked capture origin limit exceeded",
                ));
            }
            if new_track_count > self.limits.max_tracks_per_origin {
                return Err(CaptureError::LimitExceeded(
                    "per-origin live capture track limit exceeded",
                ));
            }
        }

        // Determine whether cached AllowOrigin covers all requested kinds.
        // Display capture always requires an explicit prompt.
        let needs_prompt = kinds.iter().any(|kind| {
            if *kind == CaptureKind::Display {
                return true;
            }
            match self.origins.get(&origin_key) {
                Some(state) => !state.persistent_grants.contains(kind),
                None => true,
            }
        });

        let decision = if needs_prompt {
            self.prompt.prompt(&request.origin, &kinds)
        } else {
            CapturePermissionDecision::AllowOrigin
        };

        if decision == CapturePermissionDecision::Deny {
            return Err(CaptureError::NotAllowedError(
                "trusted permission prompt denied media capture",
            ));
        }

        let state = self
            .origins
            .entry(origin_key)
            .or_insert_with(|| OriginCaptureState::new(request.origin.clone()));
        state.prune_ended();
        if state.revoked.load(Ordering::SeqCst) {
            state.revoked = Arc::new(AtomicBool::new(false));
        }

        if decision == CapturePermissionDecision::AllowOrigin {
            for &kind in &kinds {
                if kind != CaptureKind::Display {
                    state.persistent_grants.insert(kind);
                }
            }
        }

        let mut tracks = Vec::with_capacity(kinds.len());
        for kind in kinds {
            let label = match kind {
                CaptureKind::Audio => "Default Microphone".to_string(),
                CaptureKind::Video => "Default Camera".to_string(),
                CaptureKind::Display => "Shared Display".to_string(),
            };
            let (track, ended_flag) =
                MediaStreamTrack::new_managed(kind, label, Arc::clone(&state.revoked));
            state.tracks.push((kind, ended_flag));
            tracks.push(track);
        }

        Ok(MediaStream::new(tracks))
    }

    /// Return active browser-chrome capture indicators for all currently live
    /// tracks across all origins.
    pub fn active_indicators(&self) -> Vec<CaptureIndicator> {
        let mut indicators = Vec::new();
        for state in self.origins.values() {
            if state.revoked.load(Ordering::SeqCst) {
                continue;
            }
            let mut counts: BTreeMap<CaptureKind, usize> = BTreeMap::new();
            for (kind, ended) in &state.tracks {
                if !ended.load(Ordering::SeqCst) {
                    *counts.entry(*kind).or_insert(0) += 1;
                }
            }
            for (kind, active_tracks) in counts {
                indicators.push(CaptureIndicator {
                    origin: state.origin.clone(),
                    kind,
                    active_tracks,
                });
            }
        }
        indicators
    }

    /// Whether `origin` currently holds a cached [`CapturePermissionDecision::AllowOrigin`]
    /// grant for `kind`.
    pub fn has_origin_grant(&self, origin: &Origin, kind: CaptureKind) -> bool {
        let key = origin.serialize();
        self.origins
            .get(&key)
            .is_some_and(|state| state.persistent_grants.contains(&kind))
    }

    /// Immediately revoke all capture grants for `origin` and end every live
    /// track (and its clones) issued to that origin. Returns the number of
    /// live tracks that were ended.
    pub fn revoke_origin(&mut self, origin: &Origin) -> usize {
        let key = origin.serialize();
        let Some(state) = self.origins.remove(&key) else {
            return 0;
        };
        let live_before = state.live_track_count();
        state.revoked.store(true, Ordering::SeqCst);
        for (_, ended) in &state.tracks {
            ended.store(true, Ordering::SeqCst);
        }
        live_before
    }
}

// ===========================================================================
// Part 2: WebRTC Limits, Errors, SDP, ICE, DTLS-SRTP, SCTP, PeerConnection
// ===========================================================================

/// Explicit resource budgets for WebRTC SDP, ICE, SRTP, and data channels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WebRtcLimits {
    /// Maximum SDP document size in bytes.
    pub max_sdp_bytes: usize,
    /// Maximum `m=` media sections in a single SDP description.
    pub max_media_sections: usize,
    /// Maximum ICE candidates stored per peer (local or remote).
    pub max_ice_candidates: usize,
    /// Maximum concurrent [`RtcDataChannel`] instances per peer.
    pub max_data_channels: usize,
    /// Maximum queued messages per data channel direction.
    pub max_queued_messages: usize,
    /// Maximum queued payload bytes per data channel direction.
    pub max_queued_bytes: usize,
    /// Maximum SRTP packet size in bytes (including header and GCM tag).
    pub max_srtp_packet_bytes: usize,
    /// Maximum media tracks attached to a peer connection.
    pub max_tracks: usize,
}

impl Default for WebRtcLimits {
    fn default() -> Self {
        Self {
            max_sdp_bytes: 64 * 1024,
            max_media_sections: 16,
            max_ice_candidates: 64,
            max_data_channels: 32,
            max_queued_messages: 128,
            max_queued_bytes: 256 * 1024,
            max_srtp_packet_bytes: 16 * 1024,
            max_tracks: 16,
        }
    }
}

impl WebRtcLimits {
    /// Validate that all configured limits are non-zero and consistent.
    pub fn validate(&self) -> Result<(), WebRtcError> {
        if self.max_sdp_bytes == 0
            || self.max_media_sections == 0
            || self.max_ice_candidates == 0
            || self.max_data_channels == 0
            || self.max_queued_messages == 0
            || self.max_queued_bytes == 0
            || self.max_srtp_packet_bytes < RTP_FIXED_HEADER_LEN + SRTP_GCM_TAG_LEN
            || self.max_tracks == 0
        {
            return Err(WebRtcError::InvalidConfig(
                "WebRTC limits must be non-zero and allow at least one SRTP packet",
            ));
        }
        Ok(())
    }
}

/// Errors from SRTP key derivation, encryption, decryption, or replay checks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SrtpError {
    /// Packet is shorter than the minimum RTP header (+ GCM tag for SRTP).
    PacketTooShort,
    /// Packet exceeds the configured `max_srtp_packet_bytes` budget.
    PacketTooLarge {
        /// Configured maximum packet size.
        max_bytes: usize,
        /// Actual packet size.
        actual_bytes: usize,
    },
    /// RTP fixed or extension header is malformed.
    InvalidRtpHeader(&'static str),
    /// Sequence number was already received or fell behind the replay window.
    ReplayDetected {
        /// Replayed 16-bit RTP sequence number.
        seq: u16,
    },
    /// AES-128-GCM authentication tag verification failed (tampering or wrong key).
    AuthFailed,
    /// HKDF key derivation or AEAD initialization failed.
    KeyDerivationFailed,
}

impl fmt::Display for SrtpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PacketTooShort => f.write_str("SRTP/RTP packet is too short"),
            Self::PacketTooLarge {
                max_bytes,
                actual_bytes,
            } => write!(
                f,
                "SRTP/RTP packet size {actual_bytes} exceeds limit {max_bytes}"
            ),
            Self::InvalidRtpHeader(msg) => write!(f, "invalid RTP header: {msg}"),
            Self::ReplayDetected { seq } => {
                write!(f, "SRTP replay detected for sequence number {seq}")
            }
            Self::AuthFailed => f.write_str("SRTP AES-GCM authentication failed"),
            Self::KeyDerivationFailed => f.write_str("SRTP key derivation failed"),
        }
    }
}

impl std::error::Error for SrtpError {}

/// Errors returned by WebRTC SDP, ICE, DTLS, SRTP, and DataChannel operations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WebRtcError {
    /// Configuration or limits are invalid.
    InvalidConfig(&'static str),
    /// Operation is invalid in the current [`SignalingState`] or connection state.
    InvalidState(&'static str),
    /// SDP text is syntactically invalid or missing mandatory fields.
    InvalidSdp(&'static str),
    /// SDP text exceeds [`WebRtcLimits::max_sdp_bytes`].
    SdpTooLarge {
        /// Configured maximum SDP size.
        max_bytes: usize,
        /// Actual SDP byte length.
        actual_bytes: usize,
    },
    /// SDP contains more media sections than [`WebRtcLimits::max_media_sections`].
    TooManyMediaSections {
        /// Configured limit.
        limit: usize,
    },
    /// ICE candidate line is syntactically invalid.
    InvalidIceCandidate(&'static str),
    /// Adding an ICE candidate would exceed [`WebRtcLimits::max_ice_candidates`].
    TooManyIceCandidates {
        /// Configured limit.
        limit: usize,
    },
    /// Peer DTLS certificate fingerprint did not match the remote SDP
    /// fingerprint (possible MITM attack).
    FingerprintMismatch {
        /// Fingerprint advertised in the remote SDP.
        expected: String,
        /// Fingerprint observed during the DTLS handshake.
        actual: String,
    },
    /// DTLS-SRTP transport is not yet established.
    DtlsNotEstablished,
    /// Underlying SRTP error.
    Srtp(SrtpError),
    /// Opening another data channel would exceed [`WebRtcLimits::max_data_channels`].
    DataChannelLimitExceeded {
        /// Configured limit.
        limit: usize,
    },
    /// Referenced data channel ID does not exist.
    UnknownDataChannel(u16),
    /// Data channel is not open.
    DataChannelClosed(&'static str),
    /// Data channel message or byte queue limit would be exceeded.
    QueueLimitExceeded(&'static str),
    /// Wire SCTP chunk is malformed.
    InvalidSctpChunk(&'static str),
    /// Attaching another track would exceed [`WebRtcLimits::max_tracks`].
    TrackLimitExceeded {
        /// Configured limit.
        limit: usize,
    },
    /// Randomness or cryptographic operation failed.
    CryptoError(&'static str),
}

impl fmt::Display for WebRtcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid WebRTC config: {msg}"),
            Self::InvalidState(msg) => write!(f, "invalid WebRTC state: {msg}"),
            Self::InvalidSdp(msg) => write!(f, "invalid SDP: {msg}"),
            Self::SdpTooLarge {
                max_bytes,
                actual_bytes,
            } => write!(f, "SDP size {actual_bytes} exceeds limit {max_bytes}"),
            Self::TooManyMediaSections { limit } => {
                write!(f, "SDP media sections exceed limit {limit}")
            }
            Self::InvalidIceCandidate(msg) => write!(f, "invalid ICE candidate: {msg}"),
            Self::TooManyIceCandidates { limit } => {
                write!(f, "ICE candidates exceed limit {limit}")
            }
            Self::FingerprintMismatch { expected, actual } => write!(
                f,
                "DTLS fingerprint mismatch: expected {expected}, got {actual}"
            ),
            Self::DtlsNotEstablished => f.write_str("DTLS-SRTP transport is not established"),
            Self::Srtp(err) => write!(f, "SRTP error: {err}"),
            Self::DataChannelLimitExceeded { limit } => {
                write!(f, "data channel limit exceeded (max {limit})")
            }
            Self::UnknownDataChannel(id) => write!(f, "unknown data channel {id}"),
            Self::DataChannelClosed(msg) => write!(f, "data channel closed: {msg}"),
            Self::QueueLimitExceeded(msg) => write!(f, "data channel queue limit exceeded: {msg}"),
            Self::InvalidSctpChunk(msg) => write!(f, "invalid SCTP chunk: {msg}"),
            Self::TrackLimitExceeded { limit } => write!(f, "track limit exceeded (max {limit})"),
            Self::CryptoError(msg) => write!(f, "WebRTC crypto error: {msg}"),
        }
    }
}

impl std::error::Error for WebRtcError {}

impl From<SrtpError> for WebRtcError {
    fn from(err: SrtpError) -> Self {
        Self::Srtp(err)
    }
}

// ---------------------------------------------------------------------------
// SDP (RFC 4566 / RFC 8829 JSEP)
// ---------------------------------------------------------------------------

/// JSEP session description type (RFC 8829 §4.1.8).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SdpType {
    /// Initial or updated SDP offer.
    Offer,
    /// Final SDP answer.
    Answer,
    /// Provisional SDP answer.
    Pranswer,
    /// Rollback pending local or remote offer to stable state.
    Rollback,
}

impl SdpType {
    /// Lowercase JSEP type string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Offer => "offer",
            Self::Answer => "answer",
            Self::Pranswer => "pranswer",
            Self::Rollback => "rollback",
        }
    }

    /// Parse a JSEP SDP type string.
    pub fn parse(value: &str) -> Result<Self, WebRtcError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "offer" => Ok(Self::Offer),
            "answer" => Ok(Self::Answer),
            "pranswer" => Ok(Self::Pranswer),
            "rollback" => Ok(Self::Rollback),
            _ => Err(WebRtcError::InvalidSdp("unknown SDP type")),
        }
    }
}

/// DTLS role negotiation attribute (`a=setup:`, RFC 4145 / RFC 5763).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DtlsSetup {
    /// Willing to be either DTLS client or server (offers).
    Actpass,
    /// Acts as DTLS client.
    Active,
    /// Acts as DTLS server.
    Passive,
}

impl DtlsSetup {
    /// SDP attribute value string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Actpass => "actpass",
            Self::Active => "active",
            Self::Passive => "passive",
        }
    }

    /// Parse an `a=setup:` value.
    pub fn parse(value: &str) -> Result<Self, WebRtcError> {
        match value.trim() {
            "actpass" => Ok(Self::Actpass),
            "active" => Ok(Self::Active),
            "passive" => Ok(Self::Passive),
            _ => Err(WebRtcError::InvalidSdp("invalid a=setup value")),
        }
    }
}

/// SHA-256 DTLS certificate fingerprint (`a=fingerprint:sha-256 AA:BB:...`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SdpFingerprint([u8; FINGERPRINT_LEN]);

impl SdpFingerprint {
    /// Construct from raw 32-byte SHA-256 digest.
    pub fn from_bytes(bytes: [u8; FINGERPRINT_LEN]) -> Self {
        Self(bytes)
    }

    /// Raw 32-byte SHA-256 digest.
    pub fn as_bytes(&self) -> &[u8; FINGERPRINT_LEN] {
        &self.0
    }

    /// Format as uppercase colon-separated hexadecimal pairs (`AA:BB:...`).
    pub fn to_colon_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        let mut out = String::with_capacity(FINGERPRINT_LEN * 3 - 1);
        for (idx, &byte) in self.0.iter().enumerate() {
            if idx > 0 {
                out.push(':');
            }
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
        out
    }

    /// Parse an uppercase or lowercase colon-separated SHA-256 fingerprint.
    pub fn parse_colon_hex(text: &str) -> Result<Self, WebRtcError> {
        let mut out = [0u8; FINGERPRINT_LEN];
        let mut count = 0usize;
        for part in text.trim().split(':') {
            if count >= FINGERPRINT_LEN || part.len() != 2 {
                return Err(WebRtcError::InvalidSdp(
                    "invalid SHA-256 fingerprint hex encoding",
                ));
            }
            let byte = u8::from_str_radix(part, 16)
                .map_err(|_| WebRtcError::InvalidSdp("invalid hex digit in fingerprint"))?;
            out[count] = byte;
            count += 1;
        }
        if count != FINGERPRINT_LEN {
            return Err(WebRtcError::InvalidSdp(
                "SHA-256 fingerprint must contain exactly 32 bytes",
            ));
        }
        Ok(Self(out))
    }
}

impl fmt::Display for SdpFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_colon_hex())
    }
}

/// Media type of an SDP `m=` section.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MediaKind {
    /// Audio media section (`m=audio`).
    Audio,
    /// Video media section (`m=video`).
    Video,
    /// Application / SCTP data-channel section (`m=application`).
    Application,
}

impl MediaKind {
    /// SDP `m=` media token.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Application => "application",
        }
    }

    /// Parse an SDP `m=` media token.
    pub fn parse(value: &str) -> Result<Self, WebRtcError> {
        match value {
            "audio" => Ok(Self::Audio),
            "video" => Ok(Self::Video),
            "application" => Ok(Self::Application),
            _ => Err(WebRtcError::InvalidSdp("unsupported SDP media kind")),
        }
    }
}

/// RTP payload-type codec mapping (`a=rtpmap:<pt> <name>/<clock>[/<channels>]`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RtpCodecMap {
    /// RTP payload type (0..=127).
    pub payload_type: u8,
    /// Codec encoding name (e.g. `opus`, `VP8`, `AV1`).
    pub encoding_name: String,
    /// RTP clock rate in Hz (e.g. `48000`, `90000`).
    pub clock_rate: u32,
    /// Optional channel count (e.g. `Some(2)` for stereo Opus).
    pub channels: Option<u8>,
}

/// A parsed SDP `m=` media section (RFC 4566 §5.14 / RFC 8829).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MediaSection {
    /// Media kind (`audio`, `video`, or `application`).
    pub kind: MediaKind,
    /// Transport port (usually `9` with trickle ICE).
    pub port: u16,
    /// Transport protocol (`UDP/TLS/RTP/SAVPF` or `UDP/DTLS/SCTP`).
    pub protocol: String,
    /// Format list (RTP payload types or `webrtc-datachannel`).
    pub formats: Vec<String>,
    /// Media identification tag (`a=mid:`).
    pub mid: String,
    /// ICE username fragment (`a=ice-ufrag:`).
    pub ice_ufrag: String,
    /// ICE password (`a=ice-pwd:`).
    pub ice_pwd: String,
    /// SHA-256 DTLS certificate fingerprint (`a=fingerprint:sha-256`).
    pub fingerprint: SdpFingerprint,
    /// DTLS setup role (`a=setup:`).
    pub setup: DtlsSetup,
    /// RTP codec mappings (`a=rtpmap:`).
    pub rtpmap: Vec<RtpCodecMap>,
    /// SCTP port for data-channel sections (`a=sctp-port:`).
    pub sctp_port: Option<u16>,
    /// ICE candidates embedded in this media section (`a=candidate:`).
    pub candidates: Vec<IceCandidate>,
}

/// Parsed JSEP SDP session description (RFC 4566 / RFC 8829).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionDescription {
    /// JSEP description type (`offer`, `answer`, `pranswer`, `rollback`).
    pub sdp_type: SdpType,
    /// Numeric SDP origin session ID (`o=`).
    pub session_id: u64,
    /// Numeric SDP origin session version (`o=`).
    pub session_version: u64,
    /// SDP session name (`s=`).
    pub session_name: String,
    /// Media sections (`m=`).
    pub media_sections: Vec<MediaSection>,
}

impl SessionDescription {
    /// Create an empty rollback description.
    pub fn rollback() -> Self {
        Self {
            sdp_type: SdpType::Rollback,
            session_id: 0,
            session_version: 0,
            session_name: "-".to_string(),
            media_sections: Vec::new(),
        }
    }

    /// Return the primary DTLS SHA-256 fingerprint from the first media section.
    pub fn primary_fingerprint(&self) -> Option<SdpFingerprint> {
        self.media_sections
            .first()
            .map(|section| section.fingerprint)
    }
}

/// Serialize a [`SessionDescription`] into canonical RFC 4566 / RFC 8829 SDP text.
pub fn format_sdp(desc: &SessionDescription) -> String {
    let mut out = String::new();
    out.push_str("v=0\r\n");
    out.push_str(&format!(
        "o=- {} {} IN IP4 127.0.0.1\r\n",
        desc.session_id, desc.session_version
    ));
    let name = if desc.session_name.is_empty() {
        "-"
    } else {
        desc.session_name.as_str()
    };
    out.push_str(&format!("s={name}\r\n"));
    out.push_str("t=0 0\r\n");

    if !desc.media_sections.is_empty() {
        out.push_str("a=group:BUNDLE");
        for section in &desc.media_sections {
            out.push(' ');
            out.push_str(&section.mid);
        }
        out.push_str("\r\n");
    }

    for section in &desc.media_sections {
        out.push_str(&format!(
            "m={} {} {}",
            section.kind.as_str(),
            section.port,
            section.protocol
        ));
        for fmt_item in &section.formats {
            out.push(' ');
            out.push_str(fmt_item);
        }
        out.push_str("\r\n");
        out.push_str("c=IN IP4 0.0.0.0\r\n");
        out.push_str(&format!("a=ice-ufrag:{}\r\n", section.ice_ufrag));
        out.push_str(&format!("a=ice-pwd:{}\r\n", section.ice_pwd));
        out.push_str(&format!(
            "a=fingerprint:sha-256 {}\r\n",
            section.fingerprint.to_colon_hex()
        ));
        out.push_str(&format!("a=setup:{}\r\n", section.setup.as_str()));
        out.push_str(&format!("a=mid:{}\r\n", section.mid));

        for codec in &section.rtpmap {
            if let Some(ch) = codec.channels {
                out.push_str(&format!(
                    "a=rtpmap:{} {}/{}/{}\r\n",
                    codec.payload_type, codec.encoding_name, codec.clock_rate, ch
                ));
            } else {
                out.push_str(&format!(
                    "a=rtpmap:{} {}/{}\r\n",
                    codec.payload_type, codec.encoding_name, codec.clock_rate
                ));
            }
        }
        if let Some(sctp_port) = section.sctp_port {
            out.push_str(&format!("a=sctp-port:{sctp_port}\r\n"));
        }
        for candidate in &section.candidates {
            out.push_str(&format!("a={}\r\n", format_ice_candidate(candidate)));
        }
    }

    out
}

#[derive(Default)]
struct PartialMediaSection {
    kind: Option<MediaKind>,
    port: u16,
    protocol: String,
    formats: Vec<String>,
    mid: Option<String>,
    ice_ufrag: Option<String>,
    ice_pwd: Option<String>,
    fingerprint: Option<SdpFingerprint>,
    setup: Option<DtlsSetup>,
    rtpmap: Vec<RtpCodecMap>,
    sctp_port: Option<u16>,
    candidates: Vec<IceCandidate>,
}

impl PartialMediaSection {
    fn finish(
        self,
        session_ufrag: Option<&str>,
        session_pwd: Option<&str>,
        session_fp: Option<SdpFingerprint>,
        session_setup: Option<DtlsSetup>,
    ) -> Result<MediaSection, WebRtcError> {
        let kind = self
            .kind
            .ok_or(WebRtcError::InvalidSdp("missing media kind"))?;
        let mid = self
            .mid
            .filter(|m| !m.is_empty())
            .ok_or(WebRtcError::InvalidSdp("media section missing a=mid"))?;
        let ice_ufrag = self
            .ice_ufrag
            .or_else(|| session_ufrag.map(ToOwned::to_owned))
            .ok_or(WebRtcError::InvalidSdp("media section missing a=ice-ufrag"))?;
        let ice_pwd = self
            .ice_pwd
            .or_else(|| session_pwd.map(ToOwned::to_owned))
            .ok_or(WebRtcError::InvalidSdp("media section missing a=ice-pwd"))?;
        if ice_ufrag.len() < MIN_ICE_UFRAG_LEN {
            return Err(WebRtcError::InvalidSdp("a=ice-ufrag is too short"));
        }
        if ice_pwd.len() < MIN_ICE_PWD_LEN {
            return Err(WebRtcError::InvalidSdp("a=ice-pwd is too short"));
        }
        let fingerprint = self
            .fingerprint
            .or(session_fp)
            .ok_or(WebRtcError::InvalidSdp(
                "media section missing a=fingerprint:sha-256",
            ))?;
        let setup = self
            .setup
            .or(session_setup)
            .ok_or(WebRtcError::InvalidSdp("media section missing a=setup"))?;
        Ok(MediaSection {
            kind,
            port: self.port,
            protocol: self.protocol,
            formats: self.formats,
            mid,
            ice_ufrag,
            ice_pwd,
            fingerprint,
            setup,
            rtpmap: self.rtpmap,
            sctp_port: self.sctp_port,
            candidates: self.candidates,
        })
    }
}

fn parse_rtpmap_attr(value: &str) -> Result<RtpCodecMap, WebRtcError> {
    let mut parts = value.split_whitespace();
    let pt_str = parts
        .next()
        .ok_or(WebRtcError::InvalidSdp("missing payload type in a=rtpmap"))?;
    let codec_str = parts
        .next()
        .ok_or(WebRtcError::InvalidSdp("missing codec in a=rtpmap"))?;
    if parts.next().is_some() {
        return Err(WebRtcError::InvalidSdp("trailing tokens in a=rtpmap"));
    }
    let payload_type: u8 = pt_str
        .parse()
        .map_err(|_| WebRtcError::InvalidSdp("invalid payload type in a=rtpmap"))?;
    if payload_type > 127 {
        return Err(WebRtcError::InvalidSdp("RTP payload type exceeds 127"));
    }
    let mut codec_parts = codec_str.split('/');
    let encoding_name = codec_parts
        .next()
        .filter(|name| !name.is_empty())
        .ok_or(WebRtcError::InvalidSdp("empty encoding name in a=rtpmap"))?
        .to_string();
    let clock_rate: u32 = codec_parts
        .next()
        .ok_or(WebRtcError::InvalidSdp("missing clock rate in a=rtpmap"))?
        .parse()
        .map_err(|_| WebRtcError::InvalidSdp("invalid clock rate in a=rtpmap"))?;
    if clock_rate == 0 {
        return Err(WebRtcError::InvalidSdp("clock rate must be positive"));
    }
    let channels = match codec_parts.next() {
        Some(ch_str) => {
            let ch: u8 = ch_str
                .parse()
                .map_err(|_| WebRtcError::InvalidSdp("invalid channel count in a=rtpmap"))?;
            if ch == 0 {
                return Err(WebRtcError::InvalidSdp("channel count must be positive"));
            }
            Some(ch)
        }
        None => None,
    };
    if codec_parts.next().is_some() {
        return Err(WebRtcError::InvalidSdp("too many slashes in a=rtpmap"));
    }
    Ok(RtpCodecMap {
        payload_type,
        encoding_name,
        clock_rate,
        channels,
    })
}

fn parse_fingerprint_attr(value: &str) -> Result<SdpFingerprint, WebRtcError> {
    let mut parts = value.split_whitespace();
    let algo = parts.next().ok_or(WebRtcError::InvalidSdp(
        "missing algorithm in a=fingerprint",
    ))?;
    let hex = parts
        .next()
        .ok_or(WebRtcError::InvalidSdp("missing digest in a=fingerprint"))?;
    if parts.next().is_some() {
        return Err(WebRtcError::InvalidSdp("trailing tokens in a=fingerprint"));
    }
    if !algo.eq_ignore_ascii_case("sha-256") {
        return Err(WebRtcError::InvalidSdp(
            "only sha-256 DTLS fingerprints are supported",
        ));
    }
    SdpFingerprint::parse_colon_hex(hex)
}

/// Parse an SDP string into a [`SessionDescription`] under `limits`.
pub fn parse_sdp(
    sdp_type: SdpType,
    text: &str,
    limits: &WebRtcLimits,
) -> Result<SessionDescription, WebRtcError> {
    limits.validate()?;
    if text.len() > limits.max_sdp_bytes {
        return Err(WebRtcError::SdpTooLarge {
            max_bytes: limits.max_sdp_bytes,
            actual_bytes: text.len(),
        });
    }
    if sdp_type == SdpType::Rollback && text.trim().is_empty() {
        return Ok(SessionDescription::rollback());
    }

    let mut saw_v = false;
    let mut session_id: Option<u64> = None;
    let mut session_version: Option<u64> = None;
    let mut session_name: Option<String> = None;
    let mut saw_t = false;

    let mut session_ufrag: Option<String> = None;
    let mut session_pwd: Option<String> = None;
    let mut session_fp: Option<SdpFingerprint> = None;
    let mut session_setup: Option<DtlsSetup> = None;

    let mut sections: Vec<MediaSection> = Vec::new();
    let mut current: Option<PartialMediaSection> = None;
    let mut total_candidates = 0usize;

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let bytes = line.as_bytes();
        if bytes.len() < 2 || bytes[1] != b'=' {
            return Err(WebRtcError::InvalidSdp("malformed SDP line"));
        }
        let field = bytes[0];
        let value = &line[2..];

        if !saw_v {
            if field != b'v' || value != "0" {
                return Err(WebRtcError::InvalidSdp("SDP must begin with v=0"));
            }
            saw_v = true;
            continue;
        }

        match field {
            b'v' => {
                return Err(WebRtcError::InvalidSdp("duplicate v= line"));
            }
            b'o' => {
                if current.is_some() || session_id.is_some() {
                    return Err(WebRtcError::InvalidSdp("unexpected or duplicate o= line"));
                }
                let parts: Vec<&str> = value.split_whitespace().collect();
                if parts.len() != 6 {
                    return Err(WebRtcError::InvalidSdp("o= line must have 6 fields"));
                }
                let sid: u64 = parts[1]
                    .parse()
                    .map_err(|_| WebRtcError::InvalidSdp("invalid session id in o="))?;
                let sver: u64 = parts[2]
                    .parse()
                    .map_err(|_| WebRtcError::InvalidSdp("invalid session version in o="))?;
                session_id = Some(sid);
                session_version = Some(sver);
            }
            b's' => {
                if current.is_some() || session_name.is_some() {
                    return Err(WebRtcError::InvalidSdp("unexpected or duplicate s= line"));
                }
                if value.is_empty() {
                    return Err(WebRtcError::InvalidSdp("s= session name cannot be empty"));
                }
                session_name = Some(value.to_string());
            }
            b't' => {
                if current.is_some() {
                    return Err(WebRtcError::InvalidSdp("t= line inside media section"));
                }
                let parts: Vec<&str> = value.split_whitespace().collect();
                if parts.len() != 2
                    || parts[0].parse::<u64>().is_err()
                    || parts[1].parse::<u64>().is_err()
                {
                    return Err(WebRtcError::InvalidSdp("invalid t= timing line"));
                }
                saw_t = true;
            }
            b'm' => {
                if let Some(prev) = current.take() {
                    sections.push(prev.finish(
                        session_ufrag.as_deref(),
                        session_pwd.as_deref(),
                        session_fp,
                        session_setup,
                    )?);
                }
                if sections.len() >= limits.max_media_sections {
                    return Err(WebRtcError::TooManyMediaSections {
                        limit: limits.max_media_sections,
                    });
                }
                let parts: Vec<&str> = value.split_whitespace().collect();
                if parts.len() < 4 {
                    return Err(WebRtcError::InvalidSdp(
                        "m= line requires at least 4 fields",
                    ));
                }
                let kind = MediaKind::parse(parts[0])?;
                let port: u16 = parts[1]
                    .parse()
                    .map_err(|_| WebRtcError::InvalidSdp("invalid port in m= line"))?;
                let protocol = parts[2].to_string();
                let formats = parts[3..].iter().map(|s| (*s).to_string()).collect();
                current = Some(PartialMediaSection {
                    kind: Some(kind),
                    port,
                    protocol,
                    formats,
                    ..PartialMediaSection::default()
                });
            }
            b'a' => {
                if let Some(rest) = value.strip_prefix("ice-ufrag:") {
                    if let Some(sec) = current.as_mut() {
                        sec.ice_ufrag = Some(rest.to_string());
                    } else {
                        session_ufrag = Some(rest.to_string());
                    }
                } else if let Some(rest) = value.strip_prefix("ice-pwd:") {
                    if let Some(sec) = current.as_mut() {
                        sec.ice_pwd = Some(rest.to_string());
                    } else {
                        session_pwd = Some(rest.to_string());
                    }
                } else if let Some(rest) = value.strip_prefix("fingerprint:") {
                    let fp = parse_fingerprint_attr(rest)?;
                    if let Some(sec) = current.as_mut() {
                        sec.fingerprint = Some(fp);
                    } else {
                        session_fp = Some(fp);
                    }
                } else if let Some(rest) = value.strip_prefix("setup:") {
                    let setup = DtlsSetup::parse(rest)?;
                    if let Some(sec) = current.as_mut() {
                        sec.setup = Some(setup);
                    } else {
                        session_setup = Some(setup);
                    }
                } else if let Some(rest) = value.strip_prefix("mid:") {
                    let sec = current
                        .as_mut()
                        .ok_or(WebRtcError::InvalidSdp("a=mid outside media section"))?;
                    sec.mid = Some(rest.to_string());
                } else if let Some(rest) = value.strip_prefix("rtpmap:") {
                    let sec = current
                        .as_mut()
                        .ok_or(WebRtcError::InvalidSdp("a=rtpmap outside media section"))?;
                    sec.rtpmap.push(parse_rtpmap_attr(rest)?);
                } else if let Some(rest) = value.strip_prefix("sctp-port:") {
                    let sec = current
                        .as_mut()
                        .ok_or(WebRtcError::InvalidSdp("a=sctp-port outside media section"))?;
                    let port: u16 = rest
                        .parse()
                        .map_err(|_| WebRtcError::InvalidSdp("invalid a=sctp-port value"))?;
                    if port == 0 {
                        return Err(WebRtcError::InvalidSdp("a=sctp-port must be non-zero"));
                    }
                    sec.sctp_port = Some(port);
                } else if value.starts_with("candidate:") {
                    let sec = current
                        .as_mut()
                        .ok_or(WebRtcError::InvalidSdp("a=candidate outside media section"))?;
                    if total_candidates >= limits.max_ice_candidates {
                        return Err(WebRtcError::TooManyIceCandidates {
                            limit: limits.max_ice_candidates,
                        });
                    }
                    sec.candidates.push(parse_ice_candidate(value)?);
                    total_candidates += 1;
                }
            }
            b'c' | b'b' | b'i' | b'u' | b'e' | b'p' | b'r' | b'z' | b'k' => {
                // Valid RFC 4566 fields ignored beyond syntax check.
            }
            _ => {
                return Err(WebRtcError::InvalidSdp("unknown SDP field type"));
            }
        }
    }

    if let Some(last) = current.take() {
        sections.push(last.finish(
            session_ufrag.as_deref(),
            session_pwd.as_deref(),
            session_fp,
            session_setup,
        )?);
    }

    if !saw_v {
        return Err(WebRtcError::InvalidSdp("missing v=0 line"));
    }
    let session_id = session_id.ok_or(WebRtcError::InvalidSdp("missing o= line"))?;
    let session_version = session_version.ok_or(WebRtcError::InvalidSdp("missing o= line"))?;
    let session_name = session_name.ok_or(WebRtcError::InvalidSdp("missing s= line"))?;
    if !saw_t {
        return Err(WebRtcError::InvalidSdp("missing t= line"));
    }

    Ok(SessionDescription {
        sdp_type,
        session_id,
        session_version,
        session_name,
        media_sections: sections,
    })
}

// ---------------------------------------------------------------------------
// ICE (RFC 8445)
// ---------------------------------------------------------------------------

/// Transport protocol for an [`IceCandidate`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IceProtocol {
    /// UDP transport.
    Udp,
    /// TCP transport.
    Tcp,
}

impl IceProtocol {
    /// Lowercase SDP candidate protocol string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Udp => "udp",
            Self::Tcp => "tcp",
        }
    }

    /// Parse a case-insensitive ICE protocol token.
    pub fn parse(value: &str) -> Result<Self, WebRtcError> {
        if value.eq_ignore_ascii_case("udp") {
            Ok(Self::Udp)
        } else if value.eq_ignore_ascii_case("tcp") {
            Ok(Self::Tcp)
        } else {
            Err(WebRtcError::InvalidIceCandidate("unsupported ICE protocol"))
        }
    }
}

/// Candidate type per RFC 8445 §5.1.1.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IceCandidateType {
    /// Local interface address.
    Host,
    /// Server-reflexive address (STUN).
    Srflx,
    /// Peer-reflexive address.
    Prflx,
    /// Relayed address (TURN).
    Relay,
}

impl IceCandidateType {
    /// Lowercase SDP candidate type token.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Srflx => "srflx",
            Self::Prflx => "prflx",
            Self::Relay => "relay",
        }
    }

    /// Parse an ICE candidate type token.
    pub fn parse(value: &str) -> Result<Self, WebRtcError> {
        match value {
            "host" => Ok(Self::Host),
            "srflx" => Ok(Self::Srflx),
            "prflx" => Ok(Self::Prflx),
            "relay" => Ok(Self::Relay),
            _ => Err(WebRtcError::InvalidIceCandidate(
                "unknown ICE candidate type",
            )),
        }
    }
}

/// An RFC 8445 ICE candidate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IceCandidate {
    /// Candidate foundation identifier (1..=32 ASCII alphanumeric chars).
    pub foundation: String,
    /// Component ID (`1` for RTP, `2` for RTCP).
    pub component: u16,
    /// Transport protocol (`udp` or `tcp`).
    pub protocol: IceProtocol,
    /// Candidate priority.
    pub priority: u32,
    /// Candidate IP address or `.local` mDNS hostname.
    pub address: String,
    /// Candidate transport port.
    pub port: u16,
    /// Candidate type (`host`, `srflx`, `prflx`, or `relay`).
    pub candidate_type: IceCandidateType,
}

/// Parse an RFC 8445 ICE candidate string (with or without leading
/// `a=candidate:` or `candidate:`).
pub fn parse_ice_candidate(line: &str) -> Result<IceCandidate, WebRtcError> {
    let trimmed = line.trim();
    let body = trimmed
        .strip_prefix("a=candidate:")
        .or_else(|| trimmed.strip_prefix("candidate:"))
        .unwrap_or(trimmed);

    let tokens: Vec<&str> = body.split_whitespace().collect();
    if tokens.len() < 8 {
        return Err(WebRtcError::InvalidIceCandidate(
            "ICE candidate requires at least 8 tokens",
        ));
    }
    if tokens.len() > 32 {
        return Err(WebRtcError::InvalidIceCandidate(
            "ICE candidate has too many extension tokens",
        ));
    }

    let foundation = tokens[0];
    if foundation.is_empty()
        || foundation.len() > 32
        || !foundation
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
    {
        return Err(WebRtcError::InvalidIceCandidate("invalid ICE foundation"));
    }

    let component: u16 = tokens[1]
        .parse()
        .map_err(|_| WebRtcError::InvalidIceCandidate("invalid ICE component"))?;
    if component == 0 || component > 256 {
        return Err(WebRtcError::InvalidIceCandidate(
            "ICE component must be in 1..=256",
        ));
    }

    let protocol = IceProtocol::parse(tokens[2])?;
    let priority: u32 = tokens[3]
        .parse()
        .map_err(|_| WebRtcError::InvalidIceCandidate("invalid ICE priority"))?;
    if priority == 0 {
        return Err(WebRtcError::InvalidIceCandidate(
            "ICE priority must be non-zero",
        ));
    }

    let address = tokens[4];
    if address.is_empty()
        || address.len() > 255
        || !address
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b':' || b == b'-')
    {
        return Err(WebRtcError::InvalidIceCandidate("invalid ICE address"));
    }

    let port: u16 = tokens[5]
        .parse()
        .map_err(|_| WebRtcError::InvalidIceCandidate("invalid ICE port"))?;
    if port == 0 {
        return Err(WebRtcError::InvalidIceCandidate(
            "ICE port must be non-zero",
        ));
    }

    if tokens[6] != "typ" {
        return Err(WebRtcError::InvalidIceCandidate(
            "missing 'typ' keyword in ICE candidate",
        ));
    }
    let candidate_type = IceCandidateType::parse(tokens[7])?;

    // Optional extension tokens must come in key-value pairs.
    if (tokens.len() - 8) % 2 != 0 {
        return Err(WebRtcError::InvalidIceCandidate(
            "unpaired extension attribute in ICE candidate",
        ));
    }

    Ok(IceCandidate {
        foundation: foundation.to_string(),
        component,
        protocol,
        priority,
        address: address.to_string(),
        port,
        candidate_type,
    })
}

/// Format an [`IceCandidate`] as a `candidate:...` attribute value.
pub fn format_ice_candidate(candidate: &IceCandidate) -> String {
    format!(
        "candidate:{} {} {} {} {} {} typ {}",
        candidate.foundation,
        candidate.component,
        candidate.protocol.as_str(),
        candidate.priority,
        candidate.address,
        candidate.port,
        candidate.candidate_type.as_str()
    )
}

/// ICE connection state (W3C WebRTC §4.4.4).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IceConnectionState {
    /// Initial state before candidate checks begin.
    New,
    /// Connectivity checks are in progress.
    Checking,
    /// A usable candidate pair has been found.
    Connected,
    /// ICE gathering and connectivity checks have finished.
    Completed,
    /// Connectivity checks failed for all candidate pairs.
    Failed,
    /// Liveness checks failed temporarily.
    Disconnected,
    /// ICE agent has shut down.
    Closed,
}

/// ICE candidate gathering/filtering policy for IP-leak privacy protection
/// (W3C WebRTC `RTCIceTransportPolicy`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum IcePolicy {
    /// Permit all candidate types (`host`, `srflx`, `prflx`, `relay`).
    #[default]
    All,
    /// Permit only [`IceCandidateType::Relay`] (TURN) candidates to prevent
    /// local or public IP-address leaks.
    Relay,
}

impl IcePolicy {
    /// Whether `candidate` is permitted under this policy.
    pub fn allows(self, candidate: &IceCandidate) -> bool {
        match self {
            Self::All => true,
            Self::Relay => candidate.candidate_type == IceCandidateType::Relay,
        }
    }
}

// ---------------------------------------------------------------------------
// DTLS Identity & SRTP (RFC 5764 / RFC 3711 / RFC 7714) via `ring`
// ---------------------------------------------------------------------------

/// Local DTLS certificate identity and its SHA-256 [`SdpFingerprint`].
#[derive(Clone, Debug)]
pub struct DtlsIdentity {
    cert_material: [u8; 32],
    fingerprint: SdpFingerprint,
}

impl DtlsIdentity {
    /// Generate a fresh random DTLS identity using `ring::rand::SystemRandom`.
    pub fn generate() -> Result<Self, WebRtcError> {
        let mut seed = [0u8; 32];
        SystemRandom::new()
            .fill(&mut seed)
            .map_err(|_| WebRtcError::CryptoError("failed to generate random DTLS identity"))?;
        Ok(Self::from_seed(&seed))
    }

    /// Derive a deterministic DTLS identity from a 32-byte seed (for tests and
    /// reproducible fixtures).
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        let mut cert_input = [0u8; 44];
        cert_input[..12].copy_from_slice(b"rustic-dtls:");
        cert_input[12..].copy_from_slice(seed);
        let cert_digest = digest(&SHA256, &cert_input);
        let mut cert_material = [0u8; 32];
        cert_material.copy_from_slice(cert_digest.as_ref());

        let fp_digest = digest(&SHA256, &cert_material);
        let mut fp_bytes = [0u8; FINGERPRINT_LEN];
        fp_bytes.copy_from_slice(fp_digest.as_ref());
        Self {
            cert_material,
            fingerprint: SdpFingerprint::from_bytes(fp_bytes),
        }
    }

    /// Return the SHA-256 certificate fingerprint advertised in SDP.
    pub fn fingerprint(&self) -> SdpFingerprint {
        self.fingerprint
    }

    /// Raw certificate material bytes.
    pub fn cert_material(&self) -> &[u8; 32] {
        &self.cert_material
    }

    /// Verify in constant time that the peer's DTLS certificate fingerprint
    /// matches the fingerprint advertised in the remote SDP (MITM check).
    pub fn verify_peer_fingerprint(
        expected: &SdpFingerprint,
        actual: &SdpFingerprint,
    ) -> Result<(), WebRtcError> {
        let mut diff = 0u8;
        for (&a, &b) in expected.as_bytes().iter().zip(actual.as_bytes().iter()) {
            diff |= a ^ b;
        }
        if diff == 0 {
            Ok(())
        } else {
            Err(WebRtcError::FingerprintMismatch {
                expected: expected.to_colon_hex(),
                actual: actual.to_colon_hex(),
            })
        }
    }
}

/// Minimal RTP packet representation for testing and SRTP framing (RFC 3550 §5.1).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RtpPacket {
    /// Payload type (0..=127).
    pub payload_type: u8,
    /// Marker bit.
    pub marker: bool,
    /// 16-bit RTP sequence number.
    pub sequence_number: u16,
    /// 32-bit RTP timestamp.
    pub timestamp: u32,
    /// 32-bit synchronization source identifier.
    pub ssrc: u32,
    /// Media payload bytes.
    pub payload: Vec<u8>,
}

impl RtpPacket {
    /// Encode into an RFC 3550 RTP packet (version 2, no CSRC/extension).
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(RTP_FIXED_HEADER_LEN + self.payload.len());
        out.push(0x80); // V=2, P=0, X=0, CC=0
        let second = (self.payload_type & 0x7f) | if self.marker { 0x80 } else { 0x00 };
        out.push(second);
        out.extend_from_slice(&self.sequence_number.to_be_bytes());
        out.extend_from_slice(&self.timestamp.to_be_bytes());
        out.extend_from_slice(&self.ssrc.to_be_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    /// Decode an RFC 3550 RTP packet.
    pub fn decode(bytes: &[u8]) -> Result<Self, SrtpError> {
        let (header_len, seq, ssrc) = parse_rtp_header(bytes)?;
        let marker = (bytes[1] & 0x80) != 0;
        let payload_type = bytes[1] & 0x7f;
        let timestamp = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        Ok(Self {
            payload_type,
            marker,
            sequence_number: seq,
            timestamp,
            ssrc,
            payload: bytes[header_len..].to_vec(),
        })
    }
}

fn parse_rtp_header(packet: &[u8]) -> Result<(usize, u16, u32), SrtpError> {
    if packet.len() < RTP_FIXED_HEADER_LEN {
        return Err(SrtpError::PacketTooShort);
    }
    let version = packet[0] >> 6;
    if version != 2 {
        return Err(SrtpError::InvalidRtpHeader("RTP version must be 2"));
    }
    let has_extension = (packet[0] & 0x10) != 0;
    let csrc_count = usize::from(packet[0] & 0x0f);
    let mut header_len = RTP_FIXED_HEADER_LEN
        .checked_add(csrc_count * 4)
        .ok_or(SrtpError::InvalidRtpHeader("CSRC header length overflow"))?;
    if packet.len() < header_len {
        return Err(SrtpError::PacketTooShort);
    }
    if has_extension {
        if packet.len() < header_len + 4 {
            return Err(SrtpError::PacketTooShort);
        }
        let ext_words = usize::from(u16::from_be_bytes([
            packet[header_len + 2],
            packet[header_len + 3],
        ]));
        header_len = header_len
            .checked_add(4)
            .and_then(|n| n.checked_add(ext_words * 4))
            .ok_or(SrtpError::InvalidRtpHeader("RTP extension length overflow"))?;
        if packet.len() < header_len {
            return Err(SrtpError::PacketTooShort);
        }
    }
    let seq = u16::from_be_bytes([packet[2], packet[3]]);
    let ssrc = u32::from_be_bytes([packet[8], packet[9], packet[10], packet[11]]);
    Ok((header_len, seq, ssrc))
}

struct FixedKeyLen(usize);

impl KeyType for FixedKeyLen {
    fn len(&self) -> usize {
        self.0
    }
}

/// SRTP AEAD-AES-128-GCM protection context (RFC 3711 / RFC 7714) backed by `ring`.
///
/// Derives a 16-byte AES-128-GCM key and 12-byte salt via HKDF-SHA256 and
/// maintains a 64-packet sliding replay window on `unprotect_rtp`.
pub struct SrtpContext {
    key: LessSafeKey,
    salt: [u8; 12],
    roc: u32,
    highest_index: Option<u64>,
    replay_mask: u64,
}

impl fmt::Debug for SrtpContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SrtpContext")
            .field("roc", &self.roc)
            .field("highest_index", &self.highest_index)
            .finish_non_exhaustive()
    }
}

impl SrtpContext {
    /// Derive an [`SrtpContext`] from a shared DTLS-SRTP secret and direction
    /// label using `ring::hkdf` (HKDF-SHA256).
    pub fn derive(shared_secret: &[u8], direction_label: &[u8]) -> Result<Self, SrtpError> {
        let salt = Salt::new(HKDF_SHA256, b"EXTRACTOR-dtls_srtp");
        let prk = salt.extract(shared_secret);
        let mut key_material = [0u8; 28]; // 16-byte AES-128 key + 12-byte GCM salt
        let info = [direction_label];
        prk.expand(&info, FixedKeyLen(key_material.len()))
            .map_err(|_| SrtpError::KeyDerivationFailed)?
            .fill(&mut key_material)
            .map_err(|_| SrtpError::KeyDerivationFailed)?;

        let unbound = UnboundKey::new(&AES_128_GCM, &key_material[..16])
            .map_err(|_| SrtpError::KeyDerivationFailed)?;
        let mut srtp_salt = [0u8; 12];
        srtp_salt.copy_from_slice(&key_material[16..28]);

        Ok(Self {
            key: LessSafeKey::new(unbound),
            salt: srtp_salt,
            roc: 0,
            highest_index: None,
            replay_mask: 0,
        })
    }

    fn build_nonce(&self, ssrc: u32, roc: u32, seq: u16) -> Nonce {
        // RFC 7714 §8.1: 12-byte IV = salt XOR (0x0000 || SSRC || ROC || SEQ).
        let mut iv = self.salt;
        let ssrc_bytes = ssrc.to_be_bytes();
        let roc_bytes = roc.to_be_bytes();
        let seq_bytes = seq.to_be_bytes();
        for i in 0..4 {
            iv[2 + i] ^= ssrc_bytes[i];
            iv[6 + i] ^= roc_bytes[i];
        }
        iv[10] ^= seq_bytes[0];
        iv[11] ^= seq_bytes[1];
        Nonce::assume_unique_for_key(iv)
    }

    fn estimate_index(&self, seq: u16) -> (u32, u64) {
        match self.highest_index {
            None => (0, u64::from(seq)),
            Some(highest) => {
                let s_l = (highest & 0xffff) as u16;
                let roc = (highest >> 16) as u32;
                let v = if s_l < 32_768 {
                    if seq.wrapping_sub(s_l) > 32_768 {
                        roc.saturating_sub(1)
                    } else {
                        roc
                    }
                } else if s_l.wrapping_sub(seq) > 32_768 {
                    roc.saturating_add(1)
                } else {
                    roc
                };
                let idx = (u64::from(v) << 16) | u64::from(seq);
                (v, idx)
            }
        }
    }

    fn check_replay(&self, index: u64, seq: u16) -> Result<(), SrtpError> {
        let Some(highest) = self.highest_index else {
            return Ok(());
        };
        if index > highest {
            return Ok(());
        }
        let delta = highest - index;
        if delta >= 64 {
            return Err(SrtpError::ReplayDetected { seq });
        }
        if (self.replay_mask & (1u64 << delta)) != 0 {
            return Err(SrtpError::ReplayDetected { seq });
        }
        Ok(())
    }

    fn record_replay(&mut self, index: u64, roc: u32) {
        match self.highest_index {
            None => {
                self.highest_index = Some(index);
                self.replay_mask = 1;
                self.roc = roc;
            }
            Some(highest) => {
                if index > highest {
                    let shift = index - highest;
                    if shift >= 64 {
                        self.replay_mask = 1;
                    } else {
                        self.replay_mask = (self.replay_mask << shift) | 1;
                    }
                    self.highest_index = Some(index);
                    self.roc = roc;
                } else {
                    let delta = highest - index;
                    if delta < 64 {
                        self.replay_mask |= 1u64 << delta;
                    }
                }
            }
        }
    }

    /// Protect a plaintext RTP packet into an authenticated SRTP packet using
    /// AES-128-GCM (RTP header as AAD, payload encrypted + 16-byte tag).
    pub fn protect_rtp(
        &mut self,
        rtp_packet: &[u8],
        max_packet_bytes: usize,
    ) -> Result<Vec<u8>, SrtpError> {
        let protected_len =
            rtp_packet
                .len()
                .checked_add(SRTP_GCM_TAG_LEN)
                .ok_or(SrtpError::PacketTooLarge {
                    max_bytes: max_packet_bytes,
                    actual_bytes: usize::MAX,
                })?;
        if protected_len > max_packet_bytes {
            return Err(SrtpError::PacketTooLarge {
                max_bytes: max_packet_bytes,
                actual_bytes: protected_len,
            });
        }

        let (header_len, seq, ssrc) = parse_rtp_header(rtp_packet)?;
        let (roc, index) = self.estimate_index(seq);
        let nonce = self.build_nonce(ssrc, roc, seq);
        let header = &rtp_packet[..header_len];
        let mut payload = rtp_packet[header_len..].to_vec();

        self.key
            .seal_in_place_append_tag(nonce, Aad::from(header), &mut payload)
            .map_err(|_| SrtpError::AuthFailed)?;

        self.record_replay(index, roc);

        let mut out = Vec::with_capacity(header_len + payload.len());
        out.extend_from_slice(header);
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// Verify and decrypt an SRTP packet into a plaintext RTP packet,
    /// rejecting tampered packets and replayed sequence numbers.
    pub fn unprotect_rtp(
        &mut self,
        srtp_packet: &[u8],
        max_packet_bytes: usize,
    ) -> Result<Vec<u8>, SrtpError> {
        if srtp_packet.len() > max_packet_bytes {
            return Err(SrtpError::PacketTooLarge {
                max_bytes: max_packet_bytes,
                actual_bytes: srtp_packet.len(),
            });
        }

        let (header_len, seq, ssrc) = parse_rtp_header(srtp_packet)?;
        if srtp_packet.len() < header_len + SRTP_GCM_TAG_LEN {
            return Err(SrtpError::PacketTooShort);
        }

        let (roc, index) = self.estimate_index(seq);
        self.check_replay(index, seq)?;

        let nonce = self.build_nonce(ssrc, roc, seq);
        let header = &srtp_packet[..header_len];
        let mut ciphertext = srtp_packet[header_len..].to_vec();

        let plaintext = self
            .key
            .open_in_place(nonce, Aad::from(header), &mut ciphertext)
            .map_err(|_| SrtpError::AuthFailed)?;

        // Update replay window only after AEAD verification succeeds (RFC 3711 §3.3.1).
        self.record_replay(index, roc);

        let mut out = Vec::with_capacity(header_len + plaintext.len());
        out.extend_from_slice(header);
        out.extend_from_slice(plaintext);
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// SCTP Data Channel Framing & `RtcDataChannel`
// ---------------------------------------------------------------------------

/// Simplified SCTP chunk framing for WebRTC data channels (RFC 4960 / RFC 8831).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SctpChunk {
    /// SCTP DATA chunk carrying a data-channel message.
    Data {
        /// Transmission Sequence Number.
        tsn: u32,
        /// SCTP stream identifier (data channel ID).
        stream_id: u16,
        /// Per-stream sequence number.
        stream_seq: u16,
        /// Whether ordered delivery is requested.
        ordered: bool,
        /// Message payload bytes.
        payload: Vec<u8>,
    },
    /// SCTP Selective Acknowledgement chunk.
    Sack {
        /// Cumulative TSN acknowledged.
        cumulative_tsn_ack: u32,
        /// Advertised receiver window credit in bytes.
        a_rwnd: u32,
    },
}

impl SctpChunk {
    /// Encode this chunk into a length-prefixed wire frame.
    pub fn encode(&self) -> Result<Vec<u8>, WebRtcError> {
        match self {
            Self::Data {
                tsn,
                stream_id,
                stream_seq,
                ordered,
                payload,
            } => {
                let total_len = SCTP_DATA_HEADER_LEN
                    .checked_add(payload.len())
                    .ok_or(WebRtcError::InvalidSctpChunk("SCTP DATA length overflow"))?;
                let len_u16 = u16::try_from(total_len)
                    .map_err(|_| WebRtcError::InvalidSctpChunk("SCTP DATA chunk exceeds u16"))?;
                let flags = if *ordered {
                    0x03 // B=1, E=1, U=0
                } else {
                    0x03 | SCTP_DATA_FLAG_UNORDERED
                };
                let mut out = Vec::with_capacity(total_len);
                out.push(SCTP_CHUNK_TYPE_DATA);
                out.push(flags);
                out.extend_from_slice(&len_u16.to_be_bytes());
                out.extend_from_slice(&tsn.to_be_bytes());
                out.extend_from_slice(&stream_id.to_be_bytes());
                out.extend_from_slice(&stream_seq.to_be_bytes());
                out.extend_from_slice(payload);
                Ok(out)
            }
            Self::Sack {
                cumulative_tsn_ack,
                a_rwnd,
            } => {
                let mut out = Vec::with_capacity(SCTP_SACK_LEN + 2);
                out.push(SCTP_CHUNK_TYPE_SACK);
                out.push(0x00);
                out.extend_from_slice(&(12u16).to_be_bytes());
                out.extend_from_slice(&cumulative_tsn_ack.to_be_bytes());
                out.extend_from_slice(&a_rwnd.to_be_bytes());
                Ok(out)
            }
        }
    }

    /// Decode an [`SctpChunk`] from wire bytes under `max_bytes`.
    pub fn decode(bytes: &[u8], max_bytes: usize) -> Result<Self, WebRtcError> {
        if bytes.len() > max_bytes {
            return Err(WebRtcError::InvalidSctpChunk(
                "SCTP chunk exceeds configured byte limit",
            ));
        }
        if bytes.len() < 4 {
            return Err(WebRtcError::InvalidSctpChunk("SCTP chunk truncated"));
        }
        let chunk_type = bytes[0];
        let flags = bytes[1];
        let declared_len = usize::from(u16::from_be_bytes([bytes[2], bytes[3]]));
        if declared_len != bytes.len() {
            return Err(WebRtcError::InvalidSctpChunk("SCTP chunk length mismatch"));
        }
        match chunk_type {
            SCTP_CHUNK_TYPE_DATA => {
                if bytes.len() < SCTP_DATA_HEADER_LEN {
                    return Err(WebRtcError::InvalidSctpChunk("SCTP DATA header truncated"));
                }
                let tsn = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
                let stream_id = u16::from_be_bytes([bytes[8], bytes[9]]);
                let stream_seq = u16::from_be_bytes([bytes[10], bytes[11]]);
                let ordered = (flags & SCTP_DATA_FLAG_UNORDERED) == 0;
                Ok(Self::Data {
                    tsn,
                    stream_id,
                    stream_seq,
                    ordered,
                    payload: bytes[SCTP_DATA_HEADER_LEN..].to_vec(),
                })
            }
            SCTP_CHUNK_TYPE_SACK => {
                if bytes.len() != 12 {
                    return Err(WebRtcError::InvalidSctpChunk("invalid SCTP SACK length"));
                }
                let cumulative_tsn_ack =
                    u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
                let a_rwnd = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
                Ok(Self::Sack {
                    cumulative_tsn_ack,
                    a_rwnd,
                })
            }
            _ => Err(WebRtcError::InvalidSctpChunk("unknown SCTP chunk type")),
        }
    }
}

/// Configuration for creating an [`RtcDataChannel`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RtcDataChannelConfig {
    /// Channel label.
    pub label: String,
    /// Whether messages must be delivered in order.
    pub ordered: bool,
    /// Optional maximum number of retransmissions (partial reliability).
    pub max_retransmits: Option<u16>,
    /// Application subprotocol string.
    pub protocol: String,
}

impl RtcDataChannelConfig {
    /// Create a default ordered, reliable data channel config with `label`.
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            ordered: true,
            max_retransmits: None,
            protocol: String::new(),
        }
    }
}

/// Lifecycle state of an [`RtcDataChannel`] (W3C WebRTC §6.2).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DataChannelState {
    /// Channel is waiting for DTLS/SCTP transport establishment.
    Connecting,
    /// Channel is open for sending and receiving messages.
    Open,
    /// Channel close has been initiated.
    Closing,
    /// Channel is closed.
    Closed,
}

/// A bounded WebRTC data channel carrying application messages over SCTP.
#[derive(Clone, Debug)]
pub struct RtcDataChannel {
    id: u16,
    config: RtcDataChannelConfig,
    state: DataChannelState,
    next_stream_seq: u16,
    inbound: VecDeque<Vec<u8>>,
    inbound_bytes: usize,
    outbound_bytes: usize,
}

impl RtcDataChannel {
    fn new(id: u16, config: RtcDataChannelConfig, state: DataChannelState) -> Self {
        Self {
            id,
            config,
            state,
            next_stream_seq: 0,
            inbound: VecDeque::new(),
            inbound_bytes: 0,
            outbound_bytes: 0,
        }
    }

    /// SCTP stream identifier of this channel.
    pub fn id(&self) -> u16 {
        self.id
    }

    /// Channel configuration.
    pub fn config(&self) -> &RtcDataChannelConfig {
        &self.config
    }

    /// Current [`DataChannelState`].
    pub fn state(&self) -> DataChannelState {
        self.state
    }

    /// Total queued inbound payload bytes awaiting [`Self::recv`].
    pub fn buffered_inbound_bytes(&self) -> usize {
        self.inbound_bytes
    }

    /// Total queued outbound payload bytes.
    pub fn buffered_outbound_bytes(&self) -> usize {
        self.outbound_bytes
    }

    /// Number of queued inbound messages awaiting [`Self::recv`].
    pub fn queued_messages(&self) -> usize {
        self.inbound.len()
    }

    /// Pop the next received message from this channel, if any.
    pub fn recv(&mut self) -> Option<Vec<u8>> {
        let msg = self.inbound.pop_front()?;
        self.inbound_bytes = self.inbound_bytes.saturating_sub(msg.len());
        Some(msg)
    }

    /// Close this data channel.
    pub fn close(&mut self) {
        self.state = DataChannelState::Closed;
    }

    fn push_inbound(&mut self, payload: Vec<u8>, limits: &WebRtcLimits) -> Result<(), WebRtcError> {
        if self.state != DataChannelState::Open {
            return Err(WebRtcError::DataChannelClosed(
                "cannot receive on non-open data channel",
            ));
        }
        if self.inbound.len() >= limits.max_queued_messages {
            return Err(WebRtcError::QueueLimitExceeded(
                "data channel inbound message count limit exceeded",
            ));
        }
        let next_bytes = self.inbound_bytes.checked_add(payload.len()).ok_or(
            WebRtcError::QueueLimitExceeded("data channel byte count overflow"),
        )?;
        if next_bytes > limits.max_queued_bytes {
            return Err(WebRtcError::QueueLimitExceeded(
                "data channel inbound byte limit exceeded",
            ));
        }
        self.inbound_bytes = next_bytes;
        self.inbound.push_back(payload);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// JSEP Signaling State & `RtcPeerConnection` / `RtcPeerPair`
// ---------------------------------------------------------------------------

/// JSEP signaling state machine (W3C WebRTC §4.4.1 / RFC 8829).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SignalingState {
    /// No offer/answer exchange in progress.
    Stable,
    /// A local offer has been applied; awaiting remote answer or rollback.
    HaveLocalOffer,
    /// A remote offer has been applied; awaiting local answer or rollback.
    HaveRemoteOffer,
    /// The peer connection has been closed.
    Closed,
}

/// Configuration for [`RtcPeerConnection`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RtcPeerConfig {
    /// ICE candidate privacy policy (`All` or `Relay`).
    pub ice_policy: IcePolicy,
    /// Explicit resource budgets.
    pub limits: WebRtcLimits,
}

/// A WebRTC peer connection managing JSEP signaling, ICE candidates, DTLS-SRTP
/// verification/encryption, media tracks, and SCTP data channels.
#[derive(Debug)]
pub struct RtcPeerConnection {
    config: RtcPeerConfig,
    identity: DtlsIdentity,
    ice_ufrag: String,
    ice_pwd: String,
    session_id: u64,
    session_version: u64,
    signaling_state: SignalingState,
    ice_state: IceConnectionState,
    local_description: Option<SessionDescription>,
    remote_description: Option<SessionDescription>,
    local_candidates: Vec<IceCandidate>,
    remote_candidates: Vec<IceCandidate>,
    tracks: Vec<MediaStreamTrack>,
    data_channels: BTreeMap<u16, RtcDataChannel>,
    next_channel_id: u16,
    next_tsn: u32,
    dtls_verified: bool,
    srtp_send: Option<SrtpContext>,
    srtp_recv: Option<SrtpContext>,
}

impl RtcPeerConnection {
    /// Create a new peer connection with a fresh random [`DtlsIdentity`].
    pub fn new(config: RtcPeerConfig) -> Result<Self, WebRtcError> {
        config.limits.validate()?;
        let identity = DtlsIdentity::generate()?;
        Ok(Self::from_identity(config, identity))
    }

    /// Create a new peer connection with a deterministic [`DtlsIdentity`] from
    /// `seed` (for reproducible tests and fixtures).
    pub fn from_seed(config: RtcPeerConfig, seed: &[u8; 32]) -> Result<Self, WebRtcError> {
        config.limits.validate()?;
        let identity = DtlsIdentity::from_seed(seed);
        Ok(Self::from_identity(config, identity))
    }

    fn from_identity(config: RtcPeerConfig, identity: DtlsIdentity) -> Self {
        let fingerprint = identity.fingerprint();
        let fp = fingerprint.as_bytes();
        let ice_ufrag = format!("u{:02x}{:02x}{:02x}", fp[0], fp[1], fp[2]);
        let mut ice_pwd = String::with_capacity(24);
        for &b in &fp[3..15] {
            ice_pwd.push_str(&format!("{b:02x}"));
        }
        let session_id = u64::from_be_bytes([
            fp[16], fp[17], fp[18], fp[19], fp[20], fp[21], fp[22], fp[23],
        ]) & 0x7fff_ffff_ffff_ffff;

        Self {
            config,
            identity,
            ice_ufrag,
            ice_pwd,
            session_id,
            session_version: 2,
            signaling_state: SignalingState::Stable,
            ice_state: IceConnectionState::New,
            local_description: None,
            remote_description: None,
            local_candidates: Vec::new(),
            remote_candidates: Vec::new(),
            tracks: Vec::new(),
            data_channels: BTreeMap::new(),
            next_channel_id: 0,
            next_tsn: 1,
            dtls_verified: false,
            srtp_send: None,
            srtp_recv: None,
        }
    }

    /// Active peer configuration.
    pub fn config(&self) -> RtcPeerConfig {
        self.config
    }

    /// Current JSEP [`SignalingState`].
    pub fn signaling_state(&self) -> SignalingState {
        self.signaling_state
    }

    /// Current [`IceConnectionState`].
    pub fn ice_connection_state(&self) -> IceConnectionState {
        self.ice_state
    }

    /// Local DTLS SHA-256 certificate fingerprint.
    pub fn local_fingerprint(&self) -> SdpFingerprint {
        self.identity.fingerprint()
    }

    /// Whether DTLS peer fingerprint verification has succeeded.
    pub fn is_dtls_established(&self) -> bool {
        self.dtls_verified
    }

    /// Current local [`SessionDescription`], if set.
    pub fn local_description(&self) -> Option<&SessionDescription> {
        self.local_description.as_ref()
    }

    /// Current remote [`SessionDescription`], if set.
    pub fn remote_description(&self) -> Option<&SessionDescription> {
        self.remote_description.as_ref()
    }

    /// Accepted local ICE candidates.
    pub fn local_candidates(&self) -> &[IceCandidate] {
        &self.local_candidates
    }

    /// Accepted remote ICE candidates.
    pub fn remote_candidates(&self) -> &[IceCandidate] {
        &self.remote_candidates
    }

    /// Media tracks attached to this peer connection.
    pub fn tracks(&self) -> &[MediaStreamTrack] {
        &self.tracks
    }

    /// Attach a [`MediaStreamTrack`] to this peer connection.
    pub fn add_track(&mut self, track: MediaStreamTrack) -> Result<(), WebRtcError> {
        if self.signaling_state == SignalingState::Closed {
            return Err(WebRtcError::InvalidState("peer connection is closed"));
        }
        if self.tracks.len() >= self.config.limits.max_tracks {
            return Err(WebRtcError::TrackLimitExceeded {
                limit: self.config.limits.max_tracks,
            });
        }
        self.tracks.push(track);
        Ok(())
    }

    /// Create a new [`RtcDataChannel`] and return its SCTP stream ID.
    pub fn create_data_channel(
        &mut self,
        config: RtcDataChannelConfig,
    ) -> Result<u16, WebRtcError> {
        if self.signaling_state == SignalingState::Closed {
            return Err(WebRtcError::InvalidState("peer connection is closed"));
        }
        if self.data_channels.len() >= self.config.limits.max_data_channels {
            return Err(WebRtcError::DataChannelLimitExceeded {
                limit: self.config.limits.max_data_channels,
            });
        }
        let id = self.next_channel_id;
        self.next_channel_id =
            self.next_channel_id
                .checked_add(1)
                .ok_or(WebRtcError::DataChannelLimitExceeded {
                    limit: self.config.limits.max_data_channels,
                })?;
        let state = if self.dtls_verified {
            DataChannelState::Open
        } else {
            DataChannelState::Connecting
        };
        self.data_channels
            .insert(id, RtcDataChannel::new(id, config, state));
        Ok(id)
    }

    /// Look up a data channel by stream ID.
    pub fn data_channel(&self, id: u16) -> Option<&RtcDataChannel> {
        self.data_channels.get(&id)
    }

    /// Look up a mutable data channel by stream ID.
    pub fn data_channel_mut(&mut self, id: u16) -> Option<&mut RtcDataChannel> {
        self.data_channels.get_mut(&id)
    }

    /// Create an SDP offer reflecting attached media tracks and data channels.
    pub fn create_offer(&self) -> Result<SessionDescription, WebRtcError> {
        if self.signaling_state == SignalingState::Closed {
            return Err(WebRtcError::InvalidState("peer connection is closed"));
        }
        if self.signaling_state != SignalingState::Stable
            && self.signaling_state != SignalingState::HaveLocalOffer
        {
            return Err(WebRtcError::InvalidState(
                "create_offer requires Stable or HaveLocalOffer signaling state",
            ));
        }

        let mut sections = Vec::new();
        let mut mid_idx = 0usize;

        for track in &self.tracks {
            if sections.len() >= self.config.limits.max_media_sections {
                return Err(WebRtcError::TooManyMediaSections {
                    limit: self.config.limits.max_media_sections,
                });
            }
            let (kind, fmt_pt, rtpmap) = match track.kind() {
                CaptureKind::Audio => (
                    MediaKind::Audio,
                    "111",
                    vec![RtpCodecMap {
                        payload_type: 111,
                        encoding_name: "opus".to_string(),
                        clock_rate: 48_000,
                        channels: Some(2),
                    }],
                ),
                CaptureKind::Video | CaptureKind::Display => (
                    MediaKind::Video,
                    "96",
                    vec![RtpCodecMap {
                        payload_type: 96,
                        encoding_name: "VP8".to_string(),
                        clock_rate: 90_000,
                        channels: None,
                    }],
                ),
            };
            sections.push(MediaSection {
                kind,
                port: 9,
                protocol: "UDP/TLS/RTP/SAVPF".to_string(),
                formats: vec![fmt_pt.to_string()],
                mid: mid_idx.to_string(),
                ice_ufrag: self.ice_ufrag.clone(),
                ice_pwd: self.ice_pwd.clone(),
                fingerprint: self.identity.fingerprint(),
                setup: DtlsSetup::Actpass,
                rtpmap,
                sctp_port: None,
                candidates: self.local_candidates.clone(),
            });
            mid_idx += 1;
        }

        if !self.data_channels.is_empty() || sections.is_empty() {
            if sections.len() >= self.config.limits.max_media_sections {
                return Err(WebRtcError::TooManyMediaSections {
                    limit: self.config.limits.max_media_sections,
                });
            }
            sections.push(MediaSection {
                kind: MediaKind::Application,
                port: 9,
                protocol: "UDP/DTLS/SCTP".to_string(),
                formats: vec!["webrtc-datachannel".to_string()],
                mid: mid_idx.to_string(),
                ice_ufrag: self.ice_ufrag.clone(),
                ice_pwd: self.ice_pwd.clone(),
                fingerprint: self.identity.fingerprint(),
                setup: DtlsSetup::Actpass,
                rtpmap: Vec::new(),
                sctp_port: Some(5000),
                candidates: self.local_candidates.clone(),
            });
        }

        Ok(SessionDescription {
            sdp_type: SdpType::Offer,
            session_id: self.session_id,
            session_version: self.session_version,
            session_name: "-".to_string(),
            media_sections: sections,
        })
    }

    /// Create an SDP answer matching the current remote offer.
    pub fn create_answer(&self) -> Result<SessionDescription, WebRtcError> {
        if self.signaling_state != SignalingState::HaveRemoteOffer {
            return Err(WebRtcError::InvalidState(
                "create_answer requires HaveRemoteOffer signaling state",
            ));
        }
        let remote = self
            .remote_description
            .as_ref()
            .ok_or(WebRtcError::InvalidState("missing remote offer"))?;

        let mut sections = Vec::with_capacity(remote.media_sections.len());
        for remote_sec in &remote.media_sections {
            let setup = match remote_sec.setup {
                DtlsSetup::Actpass | DtlsSetup::Passive => DtlsSetup::Active,
                DtlsSetup::Active => DtlsSetup::Passive,
            };
            sections.push(MediaSection {
                kind: remote_sec.kind,
                port: remote_sec.port,
                protocol: remote_sec.protocol.clone(),
                formats: remote_sec.formats.clone(),
                mid: remote_sec.mid.clone(),
                ice_ufrag: self.ice_ufrag.clone(),
                ice_pwd: self.ice_pwd.clone(),
                fingerprint: self.identity.fingerprint(),
                setup,
                rtpmap: remote_sec.rtpmap.clone(),
                sctp_port: remote_sec.sctp_port,
                candidates: self.local_candidates.clone(),
            });
        }

        Ok(SessionDescription {
            sdp_type: SdpType::Answer,
            session_id: self.session_id,
            session_version: self.session_version,
            session_name: "-".to_string(),
            media_sections: sections,
        })
    }

    /// Apply a local [`SessionDescription`], validating JSEP state transitions
    /// atomically.
    pub fn set_local_description(&mut self, desc: SessionDescription) -> Result<(), WebRtcError> {
        if self.signaling_state == SignalingState::Closed {
            return Err(WebRtcError::InvalidState("peer connection is closed"));
        }
        if desc.media_sections.len() > self.config.limits.max_media_sections {
            return Err(WebRtcError::TooManyMediaSections {
                limit: self.config.limits.max_media_sections,
            });
        }

        let next_state = match (self.signaling_state, desc.sdp_type) {
            (SignalingState::Stable | SignalingState::HaveLocalOffer, SdpType::Offer) => {
                SignalingState::HaveLocalOffer
            }
            (SignalingState::HaveRemoteOffer, SdpType::Answer) => SignalingState::Stable,
            (SignalingState::HaveRemoteOffer, SdpType::Pranswer) => SignalingState::HaveRemoteOffer,
            (SignalingState::HaveLocalOffer, SdpType::Rollback) => SignalingState::Stable,
            _ => {
                return Err(WebRtcError::InvalidState(
                    "invalid local description for current signaling state",
                ));
            }
        };

        if desc.sdp_type == SdpType::Rollback {
            self.local_description = None;
        } else {
            self.local_description = Some(desc);
        }
        self.signaling_state = next_state;
        Ok(())
    }

    /// Apply a remote [`SessionDescription`], validating JSEP state transitions
    /// atomically.
    pub fn set_remote_description(&mut self, desc: SessionDescription) -> Result<(), WebRtcError> {
        if self.signaling_state == SignalingState::Closed {
            return Err(WebRtcError::InvalidState("peer connection is closed"));
        }
        if desc.media_sections.len() > self.config.limits.max_media_sections {
            return Err(WebRtcError::TooManyMediaSections {
                limit: self.config.limits.max_media_sections,
            });
        }

        let next_state = match (self.signaling_state, desc.sdp_type) {
            (SignalingState::Stable | SignalingState::HaveRemoteOffer, SdpType::Offer) => {
                SignalingState::HaveRemoteOffer
            }
            (SignalingState::HaveLocalOffer, SdpType::Answer) => SignalingState::Stable,
            (SignalingState::HaveLocalOffer, SdpType::Pranswer) => SignalingState::HaveLocalOffer,
            (SignalingState::HaveRemoteOffer, SdpType::Rollback) => SignalingState::Stable,
            _ => {
                return Err(WebRtcError::InvalidState(
                    "invalid remote description for current signaling state",
                ));
            }
        };

        if desc.sdp_type == SdpType::Rollback {
            self.remote_description = None;
        } else {
            self.remote_description = Some(desc);
        }
        self.signaling_state = next_state;
        Ok(())
    }

    /// Register a gathered local [`IceCandidate`], filtering by
    /// [`IcePolicy`]. Returns `Ok(true)` if accepted or `Ok(false)` if
    /// filtered by `IcePolicy::Relay`.
    pub fn add_local_ice_candidate(
        &mut self,
        candidate: IceCandidate,
    ) -> Result<bool, WebRtcError> {
        if self.signaling_state == SignalingState::Closed {
            return Err(WebRtcError::InvalidState("peer connection is closed"));
        }
        if !self.config.ice_policy.allows(&candidate) {
            return Ok(false);
        }
        if self.local_candidates.len() >= self.config.limits.max_ice_candidates {
            return Err(WebRtcError::TooManyIceCandidates {
                limit: self.config.limits.max_ice_candidates,
            });
        }
        self.local_candidates.push(candidate);
        Ok(true)
    }

    /// Add a remote [`IceCandidate`], enforcing [`IcePolicy`] and candidate
    /// budgets. Returns `Ok(true)` if accepted or `Ok(false)` if filtered out
    /// by `IcePolicy::Relay`.
    pub fn add_ice_candidate(&mut self, candidate: IceCandidate) -> Result<bool, WebRtcError> {
        if self.signaling_state == SignalingState::Closed {
            return Err(WebRtcError::InvalidState("peer connection is closed"));
        }
        if self.remote_description.is_none() {
            return Err(WebRtcError::InvalidState(
                "cannot add remote ICE candidate before remote description is set",
            ));
        }
        if !self.config.ice_policy.allows(&candidate) {
            return Ok(false);
        }
        if self.remote_candidates.len() >= self.config.limits.max_ice_candidates {
            return Err(WebRtcError::TooManyIceCandidates {
                limit: self.config.limits.max_ice_candidates,
            });
        }
        self.remote_candidates.push(candidate);
        if self.ice_state == IceConnectionState::New {
            self.ice_state = IceConnectionState::Checking;
        }
        Ok(true)
    }

    /// Complete the DTLS-SRTP handshake by verifying `peer_cert_fingerprint`
    /// against the remote SDP's `a=fingerprint:sha-256` (MITM protection) and
    /// deriving directional AES-128-GCM SRTP contexts.
    pub fn complete_dtls_handshake(
        &mut self,
        peer_cert_fingerprint: &SdpFingerprint,
        shared_secret: &[u8; 32],
        is_dtls_client: bool,
    ) -> Result<(), WebRtcError> {
        if self.signaling_state == SignalingState::Closed {
            return Err(WebRtcError::InvalidState("peer connection is closed"));
        }
        let remote_fp = self
            .remote_description
            .as_ref()
            .and_then(SessionDescription::primary_fingerprint)
            .ok_or(WebRtcError::InvalidState(
                "remote description with DTLS fingerprint is required",
            ))?;

        DtlsIdentity::verify_peer_fingerprint(&remote_fp, peer_cert_fingerprint)?;

        let (send_label, recv_label) = if is_dtls_client {
            (&b"client-write-srtp"[..], &b"server-write-srtp"[..])
        } else {
            (&b"server-write-srtp"[..], &b"client-write-srtp"[..])
        };

        let send_ctx = SrtpContext::derive(shared_secret, send_label)?;
        let recv_ctx = SrtpContext::derive(shared_secret, recv_label)?;

        self.srtp_send = Some(send_ctx);
        self.srtp_recv = Some(recv_ctx);
        self.dtls_verified = true;
        self.ice_state = if !self.remote_candidates.is_empty() {
            IceConnectionState::Completed
        } else {
            IceConnectionState::Connected
        };

        for channel in self.data_channels.values_mut() {
            if channel.state == DataChannelState::Connecting {
                channel.state = DataChannelState::Open;
            }
        }
        Ok(())
    }

    /// Protect an outbound RTP packet with the established SRTP send context.
    pub fn protect_media_packet(&mut self, rtp_packet: &[u8]) -> Result<Vec<u8>, WebRtcError> {
        let max_bytes = self.config.limits.max_srtp_packet_bytes;
        let ctx = self
            .srtp_send
            .as_mut()
            .ok_or(WebRtcError::DtlsNotEstablished)?;
        Ok(ctx.protect_rtp(rtp_packet, max_bytes)?)
    }

    /// Verify and decrypt an inbound SRTP packet with the established SRTP
    /// receive context.
    pub fn unprotect_media_packet(&mut self, srtp_packet: &[u8]) -> Result<Vec<u8>, WebRtcError> {
        let max_bytes = self.config.limits.max_srtp_packet_bytes;
        let ctx = self
            .srtp_recv
            .as_mut()
            .ok_or(WebRtcError::DtlsNotEstablished)?;
        Ok(ctx.unprotect_rtp(srtp_packet, max_bytes)?)
    }

    /// Send `payload` on `channel_id`, returning an [`SctpChunk::Data`] frame
    /// for transport to the peer.
    pub fn send_data(&mut self, channel_id: u16, payload: &[u8]) -> Result<SctpChunk, WebRtcError> {
        if !self.dtls_verified {
            return Err(WebRtcError::DtlsNotEstablished);
        }
        if payload.len() > self.config.limits.max_queued_bytes {
            return Err(WebRtcError::QueueLimitExceeded(
                "payload exceeds max_queued_bytes",
            ));
        }
        let channel = self
            .data_channels
            .get_mut(&channel_id)
            .ok_or(WebRtcError::UnknownDataChannel(channel_id))?;
        if channel.state != DataChannelState::Open {
            return Err(WebRtcError::DataChannelClosed("data channel is not open"));
        }
        let stream_seq = channel.next_stream_seq;
        channel.next_stream_seq = channel.next_stream_seq.wrapping_add(1);
        let ordered = channel.config.ordered;

        let tsn = self.next_tsn;
        self.next_tsn = self.next_tsn.wrapping_add(1);

        Ok(SctpChunk::Data {
            tsn,
            stream_id: channel_id,
            stream_seq,
            ordered,
            payload: payload.to_vec(),
        })
    }

    /// Process an inbound [`SctpChunk`]. For [`SctpChunk::Data`], delivers the
    /// payload to the target [`RtcDataChannel`] (auto-opening the channel if
    /// negotiated) and returns an [`SctpChunk::Sack`].
    pub fn receive_sctp_chunk(
        &mut self,
        chunk: &SctpChunk,
    ) -> Result<Option<SctpChunk>, WebRtcError> {
        if !self.dtls_verified {
            return Err(WebRtcError::DtlsNotEstablished);
        }
        match chunk {
            SctpChunk::Data {
                tsn,
                stream_id,
                ordered,
                payload,
                ..
            } => {
                if !self.data_channels.contains_key(stream_id) {
                    if self.data_channels.len() >= self.config.limits.max_data_channels {
                        return Err(WebRtcError::DataChannelLimitExceeded {
                            limit: self.config.limits.max_data_channels,
                        });
                    }
                    let mut cfg = RtcDataChannelConfig::new(format!("remote-{stream_id}"));
                    cfg.ordered = *ordered;
                    self.data_channels.insert(
                        *stream_id,
                        RtcDataChannel::new(*stream_id, cfg, DataChannelState::Open),
                    );
                }
                let limits = self.config.limits;
                let channel = self
                    .data_channels
                    .get_mut(stream_id)
                    .ok_or(WebRtcError::UnknownDataChannel(*stream_id))?;
                channel.push_inbound(payload.clone(), &limits)?;
                let remaining = limits
                    .max_queued_bytes
                    .saturating_sub(channel.buffered_inbound_bytes());
                let a_rwnd = u32::try_from(remaining).unwrap_or(u32::MAX);
                Ok(Some(SctpChunk::Sack {
                    cumulative_tsn_ack: *tsn,
                    a_rwnd,
                }))
            }
            SctpChunk::Sack { .. } => Ok(None),
        }
    }

    /// Close the peer connection, closing all data channels and dropping SRTP keys.
    pub fn close(&mut self) {
        self.signaling_state = SignalingState::Closed;
        self.ice_state = IceConnectionState::Closed;
        self.dtls_verified = false;
        self.srtp_send = None;
        self.srtp_recv = None;
        for channel in self.data_channels.values_mut() {
            channel.close();
        }
    }
}

/// An in-memory loopback pair of [`RtcPeerConnection`]s exercising full
/// Offer -> Answer -> ICE -> DTLS fingerprint check -> SRTP media -> SCTP
/// DataChannel exchange.
#[derive(Debug)]
pub struct RtcPeerPair {
    /// Offering peer (DTLS server / passive or actpass).
    pub caller: RtcPeerConnection,
    /// Answering peer (DTLS client / active).
    pub callee: RtcPeerConnection,
}

impl RtcPeerPair {
    /// Connect a caller and callee end-to-end in memory through SDP
    /// serialization/parsing, ICE candidate exchange, DTLS fingerprint
    /// verification, and SRTP key derivation. Returns `(pair, data_channel_id)`.
    pub fn connect_loopback(
        caller_config: RtcPeerConfig,
        callee_config: RtcPeerConfig,
        data_channel_label: &str,
        tracks: Vec<MediaStreamTrack>,
    ) -> Result<(Self, u16), WebRtcError> {
        let mut caller = RtcPeerConnection::from_seed(caller_config, &[0x11; 32])?;
        let mut callee = RtcPeerConnection::from_seed(callee_config, &[0x22; 32])?;

        for track in tracks {
            caller.add_track(track)?;
        }
        let channel_id =
            caller.create_data_channel(RtcDataChannelConfig::new(data_channel_label))?;

        let caller_cand = IceCandidate {
            foundation: "1".to_string(),
            component: 1,
            protocol: IceProtocol::Udp,
            priority: 2_122_260_223,
            address: "127.0.0.1".to_string(),
            port: 50_000,
            candidate_type: if caller_config.ice_policy == IcePolicy::Relay
                || callee_config.ice_policy == IcePolicy::Relay
            {
                IceCandidateType::Relay
            } else {
                IceCandidateType::Host
            },
        };
        let callee_cand = IceCandidate {
            foundation: "2".to_string(),
            component: 1,
            protocol: IceProtocol::Udp,
            priority: 2_122_260_223,
            address: "127.0.0.1".to_string(),
            port: 50_002,
            candidate_type: if caller_config.ice_policy == IcePolicy::Relay
                || callee_config.ice_policy == IcePolicy::Relay
            {
                IceCandidateType::Relay
            } else {
                IceCandidateType::Host
            },
        };
        caller.add_local_ice_candidate(caller_cand.clone())?;
        callee.add_local_ice_candidate(callee_cand.clone())?;

        // Offer -> wire SDP -> callee remote description.
        let offer = caller.create_offer()?;
        let offer_sdp = format_sdp(&offer);
        caller.set_local_description(offer)?;
        let parsed_offer = parse_sdp(SdpType::Offer, &offer_sdp, &callee_config.limits)?;
        callee.set_remote_description(parsed_offer)?;

        // Answer -> wire SDP -> caller remote description.
        let answer = callee.create_answer()?;
        let answer_sdp = format_sdp(&answer);
        callee.set_local_description(answer)?;
        let parsed_answer = parse_sdp(SdpType::Answer, &answer_sdp, &caller_config.limits)?;
        caller.set_remote_description(parsed_answer)?;

        // Exchange ICE candidates over string representation.
        let caller_cand_wire = format_ice_candidate(&caller_cand);
        let callee_cand_wire = format_ice_candidate(&callee_cand);
        callee.add_ice_candidate(parse_ice_candidate(&caller_cand_wire)?)?;
        caller.add_ice_candidate(parse_ice_candidate(&callee_cand_wire)?)?;

        // Derive shared DTLS master secret from both identities and verify fingerprints.
        let mut secret_input = [0u8; 64];
        secret_input[..32].copy_from_slice(caller.identity.cert_material());
        secret_input[32..].copy_from_slice(callee.identity.cert_material());
        let shared_digest = digest(&SHA256, &secret_input);
        let mut shared_secret = [0u8; 32];
        shared_secret.copy_from_slice(shared_digest.as_ref());

        let caller_fp = caller.local_fingerprint();
        let callee_fp = callee.local_fingerprint();
        caller.complete_dtls_handshake(&callee_fp, &shared_secret, false)?;
        callee.complete_dtls_handshake(&caller_fp, &shared_secret, true)?;

        Ok((Self { caller, callee }, channel_id))
    }

    /// Send a data-channel message from caller to callee through SCTP chunk
    /// wire encoding/decoding and SACK acknowledgement, returning the bytes
    /// popped on the callee side.
    pub fn send_data_caller_to_callee(
        &mut self,
        channel_id: u16,
        payload: &[u8],
    ) -> Result<Vec<u8>, WebRtcError> {
        let chunk = self.caller.send_data(channel_id, payload)?;
        let wire = chunk.encode()?;
        let max_wire = self
            .callee
            .config
            .limits
            .max_queued_bytes
            .saturating_add(SCTP_DATA_HEADER_LEN);
        let decoded = SctpChunk::decode(&wire, max_wire)?;
        if let Some(sack) = self.callee.receive_sctp_chunk(&decoded)? {
            let sack_wire = sack.encode()?;
            let decoded_sack = SctpChunk::decode(&sack_wire, 64)?;
            self.caller.receive_sctp_chunk(&decoded_sack)?;
        }
        self.callee
            .data_channel_mut(channel_id)
            .and_then(RtcDataChannel::recv)
            .ok_or(WebRtcError::UnknownDataChannel(channel_id))
    }

    /// Send a data-channel message from callee to caller through SCTP chunk
    /// wire encoding/decoding and SACK acknowledgement, returning the bytes
    /// popped on the caller side.
    pub fn send_data_callee_to_caller(
        &mut self,
        channel_id: u16,
        payload: &[u8],
    ) -> Result<Vec<u8>, WebRtcError> {
        let chunk = self.callee.send_data(channel_id, payload)?;
        let wire = chunk.encode()?;
        let max_wire = self
            .caller
            .config
            .limits
            .max_queued_bytes
            .saturating_add(SCTP_DATA_HEADER_LEN);
        let decoded = SctpChunk::decode(&wire, max_wire)?;
        if let Some(sack) = self.caller.receive_sctp_chunk(&decoded)? {
            let sack_wire = sack.encode()?;
            let decoded_sack = SctpChunk::decode(&sack_wire, 64)?;
            self.callee.receive_sctp_chunk(&decoded_sack)?;
        }
        self.caller
            .data_channel_mut(channel_id)
            .and_then(RtcDataChannel::recv)
            .ok_or(WebRtcError::UnknownDataChannel(channel_id))
    }

    /// Protect an RTP packet on the caller via SRTP and unprotect it on the callee.
    pub fn send_rtp_caller_to_callee(&mut self, rtp_packet: &[u8]) -> Result<Vec<u8>, WebRtcError> {
        let protected = self.caller.protect_media_packet(rtp_packet)?;
        self.callee.unprotect_media_packet(&protected)
    }
}
