//! MV2 background page lifecycle (EXT-03).
//!
//! A persistent background page starts when its extension is enabled and
//! stays until it is disabled, crashes or the OS suspends the browser. An
//! event page starts when an event it listens for arrives, and is suspended
//! after [`Lifecycle::idle_timeout`] without activity once nothing keeps it
//! alive (an open port, an unanswered message or blocking request, a
//! running task). Events that arrive while a page is starting or
//! suspended wait in a bounded queue and are delivered on start. Crashes
//! restart the page with a limit: after [`MAX_RESTARTS`] crashes within
//! [`RESTART_WINDOW`] the extension is stopped and the user is told.
//!
//! On mobile the OS may suspend the whole browser (`os_suspend`); blocking
//! does not depend on the page then: compiled filters stay in the network
//! broker, and request callbacks that cannot run in time follow their
//! listener's failure policy ([`crate::web_request`]).
//!
//! Times are host-supplied [`Duration`]s since an arbitrary origin, so the
//! machine is deterministic under test.

use std::collections::VecDeque;
use std::time::Duration;

/// Default idle time before an event page is suspended.
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(15);
/// Most events queued for a page that is not running.
pub const MAX_PENDING_EVENTS: usize = 256;
/// Crashes tolerated within [`RESTART_WINDOW`].
pub const MAX_RESTARTS: usize = 3;
/// The window in which crashes count toward [`MAX_RESTARTS`].
pub const RESTART_WINDOW: Duration = Duration::from_secs(60);
/// Longest time a page may take to start before it counts as crashed.
pub const START_DEADLINE: Duration = Duration::from_secs(10);

/// The page's state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    /// Never started (or disabled).
    Stopped,
    /// The host is loading the page.
    Starting {
        /// When loading began.
        since: Duration,
    },
    /// Running.
    Running,
    /// An event page unloaded for idleness; restarts on its next event.
    Suspended,
    /// The OS suspended the browser (mobile background); restarts on resume.
    OsSuspended,
    /// Stopped after too many crashes; needs the user to re-enable.
    Failed,
}

/// What the host must do after a lifecycle call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Action {
    /// Nothing.
    None,
    /// Load the background page (then call [`Lifecycle::started`]).
    Start,
    /// Tear the page down (its contexts are unregistered).
    Unload,
    /// Deliver these queued events, in order.
    Deliver(Vec<String>),
    /// Tear down and tell the user the extension stopped.
    Fail,
}

/// One extension's background lifecycle.
#[derive(Clone, Debug)]
pub struct Lifecycle {
    persistent: bool,
    state: State,
    idle_timeout: Duration,
    last_activity: Duration,
    keepalive: u32,
    pending: VecDeque<String>,
    dropped: u64,
    crashes: VecDeque<Duration>,
}

impl Lifecycle {
    /// A lifecycle for a persistent page or an event page.
    pub fn new(persistent: bool) -> Self {
        Self {
            persistent,
            state: State::Stopped,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            last_activity: Duration::ZERO,
            keepalive: 0,
            pending: VecDeque::new(),
            dropped: 0,
            crashes: VecDeque::new(),
        }
    }

    /// The current state.
    pub fn state(&self) -> State {
        self.state
    }

    /// Whether this is a persistent page.
    pub fn persistent(&self) -> bool {
        self.persistent
    }

    /// The idle timeout for event pages.
    pub fn idle_timeout(&self) -> Duration {
        self.idle_timeout
    }

    /// Change the idle timeout.
    pub fn set_idle_timeout(&mut self, timeout: Duration) {
        self.idle_timeout = timeout;
    }

    /// Events dropped because the queue was full.
    pub fn dropped_events(&self) -> u64 {
        self.dropped
    }

    /// Events waiting for the page.
    pub fn pending_events(&self) -> usize {
        self.pending.len()
    }

    /// The extension was enabled (or the browser started).
    pub fn enable(&mut self, now: Duration) -> Action {
        match self.state {
            State::Stopped | State::Failed if self.persistent => {
                self.state = State::Starting { since: now };
                self.crashes.clear();
                Action::Start
            }
            State::Stopped | State::Failed => {
                self.state = State::Suspended;
                self.crashes.clear();
                Action::None
            }
            _ => Action::None,
        }
    }

    /// The extension was disabled or uninstalled: queued events are dropped.
    pub fn disable(&mut self) -> Action {
        let was_loaded = matches!(self.state, State::Starting { .. } | State::Running);
        self.state = State::Stopped;
        self.pending.clear();
        self.keepalive = 0;
        if was_loaded {
            Action::Unload
        } else {
            Action::None
        }
    }

    /// The page finished loading its scripts.
    pub fn started(&mut self, now: Duration) -> Action {
        if !matches!(self.state, State::Starting { .. }) {
            return Action::None;
        }
        self.state = State::Running;
        self.last_activity = now;
        if self.pending.is_empty() {
            Action::None
        } else {
            Action::Deliver(self.pending.drain(..).collect())
        }
    }

    /// An event for the page (a message, alarm, request, browser event).
    /// The host delivers it at once when `Deliver` comes back with it.
    pub fn dispatch(&mut self, event: String, now: Duration) -> Action {
        match self.state {
            State::Running => {
                self.last_activity = now;
                Action::Deliver(vec![event])
            }
            State::Stopped | State::Failed => Action::None,
            State::Starting { .. } | State::OsSuspended => {
                self.enqueue(event);
                Action::None
            }
            State::Suspended => {
                self.enqueue(event);
                self.state = State::Starting { since: now };
                Action::Start
            }
        }
    }

    fn enqueue(&mut self, event: String) {
        if self.pending.len() == MAX_PENDING_EVENTS {
            self.pending.pop_front();
            self.dropped += 1;
        }
        self.pending.push_back(event);
    }

    /// Something that keeps an event page alive began (a port opened, a
    /// response is owed).
    pub fn hold(&mut self, now: Duration) {
        self.keepalive = self.keepalive.saturating_add(1);
        self.last_activity = now;
    }

    /// A keepalive ended.
    pub fn release(&mut self, now: Duration) {
        self.keepalive = self.keepalive.saturating_sub(1);
        self.last_activity = now;
    }

    /// Periodic check: suspends idle event pages and fails pages that do
    /// not start in time.
    pub fn tick(&mut self, now: Duration) -> Action {
        match self.state {
            State::Running
                if !self.persistent
                    && self.keepalive == 0
                    && now.saturating_sub(self.last_activity) >= self.idle_timeout =>
            {
                self.state = State::Suspended;
                Action::Unload
            }
            State::Starting { since } if now.saturating_sub(since) >= START_DEADLINE => {
                self.crashed(now)
            }
            _ => Action::None,
        }
    }

    /// The page's process or script crashed.
    pub fn crashed(&mut self, now: Duration) -> Action {
        if matches!(self.state, State::Stopped | State::Failed) {
            return Action::None;
        }
        while self
            .crashes
            .front()
            .is_some_and(|&at| now.saturating_sub(at) > RESTART_WINDOW)
        {
            self.crashes.pop_front();
        }
        self.crashes.push_back(now);
        self.keepalive = 0;
        if self.crashes.len() > MAX_RESTARTS {
            self.state = State::Failed;
            self.pending.clear();
            return Action::Fail;
        }
        if self.persistent || !self.pending.is_empty() {
            self.state = State::Starting { since: now };
            Action::Start
        } else {
            self.state = State::Suspended;
            Action::Unload
        }
    }

    /// The OS suspended the browser (mobile): pages unload, events wait.
    pub fn os_suspend(&mut self) -> Action {
        match self.state {
            State::Running | State::Starting { .. } | State::Suspended => {
                let loaded = !matches!(self.state, State::Suspended);
                self.state = State::OsSuspended;
                self.keepalive = 0;
                if loaded { Action::Unload } else { Action::None }
            }
            _ => Action::None,
        }
    }

    /// The OS resumed the browser.
    pub fn os_resume(&mut self, now: Duration) -> Action {
        if self.state != State::OsSuspended {
            return Action::None;
        }
        if self.persistent || !self.pending.is_empty() {
            self.state = State::Starting { since: now };
            Action::Start
        } else {
            self.state = State::Suspended;
            Action::None
        }
    }

    /// Whether a blocking callback can run now without waiting for a start.
    pub fn can_answer_now(&self) -> bool {
        self.state == State::Running
    }
}
