//! Smooth scrolling, kinetic deceleration, touchpad gestures and overscroll
//! rubber-banding (`ui.scrolling`).

/// CSS `overscroll-behavior` policy for a scroll container.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OverscrollBehavior {
    /// Allow rubber-band glow/bounce and scroll chaining.
    #[default]
    Auto,
    /// Allow local bounce, block chaining to parent scrollers / navigation.
    Contain,
    /// Disable overscroll bounce and chaining completely.
    None,
}

/// Smooth-scroll animation state (ease-out cubic with target coalescing).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SmoothScrollAnimator {
    /// Current scroll offset in CSS pixels.
    pub current: f64,
    start: f64,
    target: f64,
    elapsed_ms: f64,
    duration_ms: f64,
    active: bool,
}

impl SmoothScrollAnimator {
    /// Create an idle animator at `initial` offset.
    #[must_use]
    pub const fn new(initial: f64) -> Self {
        Self {
            current: initial,
            start: initial,
            target: initial,
            elapsed_ms: 0.0,
            duration_ms: 180.0,
            active: false,
        }
    }

    /// Request a smooth scroll delta clamped to `[0.0, max_scroll]`.
    /// When `reduced_motion` is true, jumps immediately without animation.
    pub fn scroll_by(
        &mut self,
        delta: f64,
        max_scroll: f64,
        duration_ms: f64,
        reduced_motion: bool,
    ) {
        let base = if self.active {
            self.target
        } else {
            self.current
        };
        let next_target = (base + delta).clamp(0.0, max_scroll.max(0.0));
        if reduced_motion || duration_ms <= 0.0 || (next_target - self.current).abs() < 0.25 {
            self.current = next_target;
            self.start = next_target;
            self.target = next_target;
            self.elapsed_ms = 0.0;
            self.active = false;
            return;
        }
        self.start = self.current;
        self.target = next_target;
        self.elapsed_ms = 0.0;
        self.duration_ms = duration_ms.clamp(16.0, 1_000.0);
        self.active = true;
    }

    /// Advance the animation by `dt_ms` milliseconds and return the updated
    /// scroll offset.
    pub fn step(&mut self, dt_ms: f64) -> f64 {
        if !self.active || dt_ms <= 0.0 {
            return self.current;
        }
        self.elapsed_ms += dt_ms;
        let t = (self.elapsed_ms / self.duration_ms).clamp(0.0, 1.0);
        // Cubic ease-out: 1 - (1 - t)^3
        let eased = 1.0 - (1.0 - t).powi(3);
        self.current = self.start + (self.target - self.start) * eased;
        if t >= 1.0 {
            self.current = self.target;
            self.active = false;
        }
        self.current
    }

    /// Whether an animation is currently running.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active
    }
}

/// Momentum / kinetic flick scroller with exponential friction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KineticScroller {
    /// Horizontal velocity in CSS px/s.
    pub vx: f64,
    /// Vertical velocity in CSS px/s.
    pub vy: f64,
    /// Exponential damping coefficient (per second).
    pub friction: f64,
    /// Velocity magnitude below which scrolling stops (CSS px/s).
    pub stop_threshold: f64,
}

impl Default for KineticScroller {
    fn default() -> Self {
        Self {
            vx: 0.0,
            vy: 0.0,
            friction: 4.5,
            stop_threshold: 12.0,
        }
    }
}

impl KineticScroller {
    /// Start a kinetic fling with initial `(vx, vy)` clamped to safe bounds.
    pub fn fling(&mut self, vx: f64, vy: f64) {
        const MAX_VEL: f64 = 12_000.0;
        self.vx = vx.clamp(-MAX_VEL, MAX_VEL);
        self.vy = vy.clamp(-MAX_VEL, MAX_VEL);
    }

    /// Stop momentum immediately (for example, on finger touch-down).
    pub fn cancel(&mut self) {
        self.vx = 0.0;
        self.vy = 0.0;
    }

    /// Whether momentum scrolling is still moving.
    #[must_use]
    pub fn is_moving(&self) -> bool {
        self.vx.hypot(self.vy) >= self.stop_threshold
    }

    /// Advance by `dt_seconds` and return `(dx, dy)` scroll displacement.
    pub fn step(&mut self, dt_seconds: f64) -> (f64, f64) {
        if !self.is_moving() || dt_seconds <= 0.0 {
            self.cancel();
            return (0.0, 0.0);
        }
        let dt = dt_seconds.min(0.1);
        let dx = self.vx * dt;
        let dy = self.vy * dt;
        let decay = (-self.friction * dt).exp();
        self.vx *= decay;
        self.vy *= decay;
        if !self.is_moving() {
            self.cancel();
        }
        (dx, dy)
    }
}

/// High-level action produced by touchpad gestures.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TouchpadAction {
    /// Pan the page by `(dx, dy)` CSS pixels.
    Scroll {
        /// Horizontal scroll delta.
        dx: f64,
        /// Vertical scroll delta.
        dy: f64,
    },
    /// Pinch-to-zoom updated zoom factor (clamped to `0.25..=5.0`).
    PinchZoom(f64),
    /// Two-finger horizontal swipe triggered history back.
    SwipeBack,
    /// Two-finger horizontal swipe triggered history forward.
    SwipeForward,
}

/// Recognizes two-finger scroll, pinch-to-zoom and horizontal swipe navigation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TouchpadGestureRecognizer {
    /// Current zoom level (`0.25..=5.0`).
    pub zoom: f64,
    swipe_accum_x: f64,
    /// Horizontal threshold in CSS pixels required to trigger swipe navigation.
    pub swipe_threshold: f64,
}

impl Default for TouchpadGestureRecognizer {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            swipe_accum_x: 0.0,
            swipe_threshold: 120.0,
        }
    }
}

impl TouchpadGestureRecognizer {
    /// Apply a pinch scale multiplier (for example, `1.05` zooms in 5%).
    pub fn on_pinch(&mut self, scale_delta: f64) -> Option<TouchpadAction> {
        if !scale_delta.is_finite() || scale_delta <= 0.0 {
            return None;
        }
        self.zoom = (self.zoom * scale_delta).clamp(0.25, 5.0);
        Some(TouchpadAction::PinchZoom(self.zoom))
    }

    /// Feed a two-finger pan delta. When `at_horizontal_edge` is true and
    /// `behavior == OverscrollBehavior::Auto`, horizontal swipes accumulate
    /// toward back/forward navigation.
    pub fn on_pan(
        &mut self,
        dx: f64,
        dy: f64,
        at_horizontal_edge: bool,
        behavior: OverscrollBehavior,
    ) -> TouchpadAction {
        if at_horizontal_edge && behavior == OverscrollBehavior::Auto && dx.abs() > dy.abs() * 1.5 {
            self.swipe_accum_x += dx;
            if self.swipe_accum_x >= self.swipe_threshold {
                self.swipe_accum_x = 0.0;
                return TouchpadAction::SwipeBack;
            }
            if self.swipe_accum_x <= -self.swipe_threshold {
                self.swipe_accum_x = 0.0;
                return TouchpadAction::SwipeForward;
            }
        } else {
            self.swipe_accum_x = 0.0;
        }
        TouchpadAction::Scroll { dx, dy }
    }

    /// Reset pending swipe accumulation when fingers lift.
    pub fn on_end(&mut self) {
        self.swipe_accum_x = 0.0;
    }
}

/// Elastic overscroll rubber-band displacement at scroll boundaries.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverscrollSpring {
    /// Current rubber-band offset in CSS pixels (positive = past top/left,
    /// negative = past bottom/right).
    pub offset: f64,
    /// Maximum rubber-band stretch in CSS pixels.
    pub max_stretch: f64,
}

impl Default for OverscrollSpring {
    fn default() -> Self {
        Self {
            offset: 0.0,
            max_stretch: 96.0,
        }
    }
}

impl OverscrollSpring {
    /// Pull past a boundary by `delta` CSS pixels using damped rubber-band
    /// resistance. Honoring [`OverscrollBehavior::None`] keeps `offset == 0.0`.
    pub fn pull(&mut self, delta: f64, behavior: OverscrollBehavior) -> f64 {
        if behavior == OverscrollBehavior::None || !delta.is_finite() {
            self.offset = 0.0;
            return 0.0;
        }
        // Progressive resistance as displacement approaches max_stretch.
        let ratio = (self.offset.abs() / self.max_stretch).clamp(0.0, 0.99);
        let damped = delta * (1.0 - ratio) * 0.55;
        self.offset = (self.offset + damped).clamp(-self.max_stretch, self.max_stretch);
        self.offset
    }

    /// Release the gesture and decay elastic offset back to 0.
    pub fn settle(&mut self, dt_seconds: f64) -> f64 {
        if self.offset.abs() < 0.25 || dt_seconds <= 0.0 {
            self.offset = 0.0;
            return 0.0;
        }
        let decay = (-14.0 * dt_seconds.min(0.1)).exp();
        self.offset *= decay;
        if self.offset.abs() < 0.25 {
            self.offset = 0.0;
        }
        self.offset
    }
}
