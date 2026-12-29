//! `rustic view`: the browser window (UI-01 on UI-02, ADR 0065, ADR 0074).
//!
//! [`crate::browser::Browser`] holds the browser's state; this module is
//! the window's [`rustic_shell::Content`]: it draws the strip, drives the
//! active tab's page and turns what the page reports into browser state.
//! The page is a long-lived renderer (`broker::live`, TD-182, ADR 0069)
//! held by one worker thread, so the window keeps answering (Stop, typing,
//! switching tabs) while a page loads: the page loads once, then frames,
//! clicks and keys go to the same renderer, which keeps its scripts and
//! timers between frames. Only the active tab has a page; switching tabs
//! loads the other tab's page again (TD-196). Results of loads the user
//! stopped or navigated away from are dropped by generation.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use rustic_base::EscapedText;
use rustic_ipc::protocol::{
    AssistiveRequest, CompositionPhase, FrameAsk, MODIFIER_ALT, MODIFIER_CONTROL, MODIFIER_META,
    MODIFIER_SHIFT,
};
use rustic_shell::{Ime, Input, Key, Lifecycle, Modifiers, Painted, Response};

use crate::browser::{Browser, Focus, Load, Target};
use crate::{broker, chrome};

/// The environment variable a test sets to drive the window through
/// `rustic_shell::Script` steps.
pub const SCRIPT_VARIABLE: &str = "RUSTIC_TEST_WINDOW_SCRIPT";
/// The directory a scripted test captures presented frames into.
pub const CAPTURE_VARIABLE: &str = "RUSTIC_TEST_WINDOW_CAPTURE";

/// What one page frame shows: everything that changes its pixels.
#[derive(Clone, Debug, PartialEq)]
struct FrameKey {
    tab: u64,
    generation: u64,
    /// Page area in CSS pixels.
    css: (u32, u32),
    scale: f64,
    zoom: f64,
    scroll: (f64, f64),
    find: Option<(String, usize)>,
    /// Bumped when the page handled input or asked for a frame (timers,
    /// animation): the same view, new pixels.
    serial: u64,
}

/// Work for the page thread.
enum Job {
    /// Load a tab's page (closing the previous one).
    Open {
        tab: u64,
        generation: u64,
        args: Vec<OsString>,
    },
    /// Close the page (an empty tab).
    Close,
    /// Paint a frame, then send the page's accessibility tree when an
    /// assistive technology is listening (`tree`).
    Frame {
        key: FrameKey,
        ask: FrameAsk,
        tree: bool,
    },
    /// Dispatch an interactive input (`Click`, `KeyPress`, etc.) and
    /// immediately paint the resulting frame in a single worker/IPC turn.
    InputAndFrame {
        input: Box<rustic_ipc::protocol::PageInput>,
        key: Box<FrameKey>,
        ask: Box<FrameAsk>,
        tree: bool,
    },
    /// A primary click on the page.
    Click { x: f64, y: f64, modifiers: u8 },
    /// A key press and release on the page.
    Key {
        key: String,
        code: String,
        modifiers: u8,
    },
    /// An assistive technology's request for one page node (ADR 0073).
    Assist {
        node: u64,
        request: AssistiveRequest,
    },
    /// An input method composition step for the focused field (TD-197).
    Compose {
        phase: CompositionPhase,
        text: String,
    },
    /// The user navigated away: freeze the page for the back/forward
    /// cache if it may enter it, else close it (ADR 0118).
    Hide,
    /// The user went back or forward to the cached page: wake it up as
    /// the tab's page of `generation`.
    Show { tab: u64, generation: u64 },
    /// The tab was shown or hidden, or the system is short of memory
    /// (`rustic_ipc::protocol::PURGE_*`; ADR 0119).
    Lifecycle { hidden: bool, purge: u8 },
}

/// Shared cross-thread wakeup handle registered by `rustic_shell`.
type SharedWaker = std::sync::Arc<std::sync::Mutex<Option<rustic_shell::Waker>>>;

fn wake_shell(waker: &SharedWaker) {
    if let Some(w) = waker.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        w.wake();
    }
}

fn send_event(events: &Sender<Event>, waker: &SharedWaker, event: Event) -> bool {
    if events.send(event).is_err() {
        return false;
    }
    wake_shell(waker);
    true
}

/// What the page thread reports.
enum Event {
    /// The page committed and is live.
    Opened {
        tab: u64,
        generation: u64,
        committed: Option<rustic_url::Url>,
    },
    /// The page could not be loaded.
    Failed {
        tab: u64,
        generation: u64,
        status: u8,
        failure: Option<broker::Failure>,
    },
    /// A frame, or why there is none.
    Frame {
        key: FrameKey,
        frame: Result<Box<broker::LiveFrame>, String>,
        error: Option<crate::error_pages::PageError>,
        notes: Vec<String>,
        /// The page's accessibility tree after the frame, when asked.
        tree: Option<Option<rustic_a11y::AxTree>>,
    },
    /// The page ran its handlers for an input.
    Handled,
    /// The page's answer to [`Job::Hide`]: why it may not be cached
    /// (empty when it is frozen and kept), or why asking failed.
    Hidden {
        blockers: Result<Vec<&'static str>, String>,
    },
}

/// The page thread's inbox, with jobs looked at but not yet taken.
struct Inbox {
    jobs: Receiver<Job>,
    held: VecDeque<Job>,
}

impl Inbox {
    /// The next job, `None` when the window is gone. Interactive input queued
    /// behind a frame runs first so clicks and keystrokes do not wait on a
    /// stale paint (never crossing a lifecycle or navigation barrier). A frame
    /// request followed by another one is skipped: only the newest view is
    /// painted.
    fn next(&mut self) -> Option<Job> {
        loop {
            while let Ok(job) = self.jobs.try_recv() {
                self.held.push_back(job);
            }
            if self.held.is_empty() {
                self.held.push_back(self.jobs.recv().ok()?);
                while let Ok(job) = self.jobs.try_recv() {
                    self.held.push_back(job);
                }
            }
            if matches!(self.held.front(), Some(Job::Frame { .. })) {
                let mut promote = None;
                for (index, job) in self.held.iter().enumerate().skip(1) {
                    match job {
                        Job::Click { .. }
                        | Job::Key { .. }
                        | Job::InputAndFrame { .. }
                        | Job::Compose { .. }
                        | Job::Assist { .. } => {
                            promote = Some(index);
                            break;
                        }
                        Job::Open { .. }
                        | Job::Close
                        | Job::Hide
                        | Job::Show { .. }
                        | Job::Lifecycle { .. } => break,
                        Job::Frame { .. } => {}
                    }
                }
                if let Some(index) = promote {
                    return self.held.remove(index);
                }
            }
            let job = self.held.pop_front()?;
            let superseded = matches!(job, Job::Frame { .. })
                && self
                    .held
                    .iter()
                    .take_while(|later| {
                        !matches!(
                            later,
                            Job::Open { .. }
                                | Job::Close
                                | Job::Hide
                                | Job::Show { .. }
                                | Job::Lifecycle { .. }
                        )
                    })
                    .any(|later| matches!(later, Job::Frame { .. }));
            if !superseded {
                return Some(job);
            }
        }
    }
}

/// How a live page's run ended.
enum Next {
    Open(Job),
    Close,
    Quit,
}

/// Run the page thread until the window is gone.
fn page_thread(mut inbox: Inbox, events: &Sender<Event>, waker: &SharedWaker) {
    let mut next = None;
    loop {
        let job = match next.take() {
            Some(job) => job,
            None => match inbox.next() {
                Some(job) => job,
                None => return,
            },
        };
        let Job::Open {
            tab,
            generation,
            args,
        } = job
        else {
            // Input for a page that is not open: nothing to do.
            continue;
        };
        let ran = broker::live(&args, |page| {
            let _ = send_event(
                events,
                waker,
                Event::Opened {
                    tab,
                    generation,
                    committed: broker::committed_url(),
                },
            );
            loop {
                let Some(job) = inbox.next() else {
                    return Next::Quit;
                };
                let event = match job {
                    open @ Job::Open { .. } => return Next::Open(open),
                    Job::Close => return Next::Close,
                    Job::Hide => {
                        let blockers = page.hide();
                        let kept = blockers.as_ref().is_ok_and(Vec::is_empty);
                        if !send_event(events, waker, Event::Hidden { blockers }) {
                            return Next::Quit;
                        }
                        if !kept {
                            return Next::Close;
                        }
                        continue;
                    }
                    Job::Show { tab, generation } => {
                        if let Err(error) = page.show() {
                            eprintln!("rustic view: {}", EscapedText(&error));
                        }
                        Event::Opened {
                            tab,
                            generation,
                            committed: broker::committed_url(),
                        }
                    }
                    Job::Frame { key, ask, tree } => {
                        let frame = page.frame(ask).map(Box::new);
                        let error = page.take_error();
                        let tree =
                            (tree && frame.is_ok()).then(|| page.accessibility().ok().flatten());
                        Event::Frame {
                            key,
                            frame,
                            error,
                            notes: page.take_notes(),
                            tree,
                        }
                    }
                    Job::InputAndFrame {
                        input,
                        key,
                        ask,
                        tree,
                    } => {
                        let frame = page.input_and_frame(*input, *ask).map(Box::new);
                        let error = page.take_error();
                        let tree =
                            (tree && frame.is_ok()).then(|| page.accessibility().ok().flatten());
                        Event::Frame {
                            key: *key,
                            frame,
                            error,
                            notes: page.take_notes(),
                            tree,
                        }
                    }
                    Job::Lifecycle { hidden, purge } => {
                        if let Err(error) = page.lifecycle(hidden, purge) {
                            eprintln!("rustic view: {}", EscapedText(&error));
                        }
                        Event::Handled
                    }
                    Job::Assist { node, request } => {
                        if let Err(error) = page.assistive(node, request) {
                            eprintln!("rustic view: {}", EscapedText(&error));
                        }
                        Event::Handled
                    }
                    Job::Compose { phase, text } => {
                        if let Err(error) = page.composition(phase, &text) {
                            eprintln!("rustic view: {}", EscapedText(&error));
                        }
                        Event::Handled
                    }
                    Job::Click { x, y, modifiers } => {
                        if let Err(error) = page.click(x, y, modifiers) {
                            eprintln!("rustic view: {}", EscapedText(&error));
                        }
                        Event::Handled
                    }
                    Job::Key {
                        key,
                        code,
                        modifiers,
                    } => {
                        if let Err(error) = page.key_press(&key, &code, false, modifiers) {
                            eprintln!("rustic view: {}", EscapedText(&error));
                        }
                        Event::Handled
                    }
                };
                if !send_event(events, waker, event) {
                    return Next::Quit;
                }
            }
        });
        match ran {
            Ok(Next::Open(open)) => next = Some(open),
            Ok(Next::Close) => {}
            Ok(Next::Quit) => return,
            Err(status) => {
                let failed = Event::Failed {
                    tab,
                    generation,
                    status,
                    failure: broker::last_failure(),
                };
                if !send_event(events, waker, failed) {
                    return;
                }
            }
        }
    }
}

/// The page thread's handles.
struct Worker {
    jobs: Sender<Job>,
    events: Receiver<Event>,
}

impl Worker {
    fn start(waker: SharedWaker) -> Result<Self, String> {
        let (jobs, inbox) = channel();
        let (outbox, events) = channel();
        std::thread::Builder::new()
            .name("rustic-view-page".into())
            .spawn(move || {
                page_thread(
                    Inbox {
                        jobs: inbox,
                        held: VecDeque::new(),
                    },
                    &outbox,
                    &waker,
                );
            })
            .map_err(|error| format!("cannot start the page thread: {error}"))?;
        Ok(Self { jobs, events })
    }
}

/// Modifier bits for the page.
fn modifier_bits(modifiers: Modifiers) -> u8 {
    let mut bits = 0;
    for (on, bit) in [
        (modifiers.ctrl, MODIFIER_CONTROL),
        (modifiers.alt, MODIFIER_ALT),
        (modifiers.shift, MODIFIER_SHIFT),
        (modifiers.meta, MODIFIER_META),
    ] {
        if on {
            bits |= bit;
        }
    }
    bits
}

/// The DOM `key` and `code` for a key the browser left to the page.
fn dom_key(key: &Key, modifiers: Modifiers) -> Option<(String, String)> {
    let named = |name: &str| Some((name.to_owned(), name.to_owned()));
    match key {
        Key::Enter => named("Enter"),
        Key::Escape => named("Escape"),
        Key::Backspace => named("Backspace"),
        Key::Delete => named("Delete"),
        Key::Tab => named("Tab"),
        Key::Left => named("ArrowLeft"),
        Key::Right => named("ArrowRight"),
        Key::Up => named("ArrowUp"),
        Key::Down => named("ArrowDown"),
        Key::Home => named("Home"),
        Key::End => named("End"),
        Key::PageUp => named("PageUp"),
        Key::PageDown => named("PageDown"),
        Key::Space => Some((" ".to_owned(), "Space".to_owned())),
        Key::Function(n) => named(&format!("F{n}")),
        Key::Character(c) => {
            let shown = if modifiers.shift {
                c.to_uppercase().collect()
            } else {
                c.to_string()
            };
            let code = if c.is_ascii_alphabetic() {
                format!("Key{}", c.to_ascii_uppercase())
            } else if c.is_ascii_digit() {
                format!("Digit{c}")
            } else {
                String::new()
            };
            Some((shown, code))
        }
    }
}

/// A frame shown in a tab.
struct Shown {
    key: FrameKey,
    surface: std::sync::Arc<rustic_raster::Surface>,
}

/// How many tabs keep a live page. Beyond this, the page of the tab shown
/// least recently is discarded and loads again when its tab is shown
/// (as browsers discard background tabs under memory pressure).
const MAX_LIVE_PAGES: usize = 6;
/// A background page that wants frames (timers, animation) gets one at
/// most this often: hidden pages are throttled, not frozen (TD-196).
const BACKGROUND_FRAME: Duration = Duration::from_secs(1);

/// Most pages the back/forward cache keeps frozen across all tabs; each
/// is a live renderer process, so this bounds their memory (ADR 0118).
const MAX_BFCACHE_PAGES: usize = 3;

/// Frozen pages kept for back and forward, by tab and history entry
/// (ADR 0118). A page is only ever given back to the tab and entry it was
/// cached for, so no page is shared across tabs; the oldest is evicted
/// beyond [`MAX_BFCACHE_PAGES`].
struct BackForwardCache<T> {
    /// Oldest first: `(tab, entry, ready, page)`, `ready` once the page
    /// confirmed it is frozen.
    pages: Vec<(u64, u64, bool, T)>,
}

impl<T> Default for BackForwardCache<T> {
    fn default() -> Self {
        Self { pages: Vec::new() }
    }
}

impl<T> BackForwardCache<T> {
    /// Keep `page` for `tab`'s `entry` (not yet ready), evicting the
    /// oldest pages beyond the bound; the evicted pages are returned.
    fn insert(&mut self, tab: u64, entry: u64, page: T) -> Vec<T> {
        let mut evicted: Vec<T> = Vec::new();
        if let Some(at) = self.position(tab, entry) {
            evicted.push(self.pages.remove(at).3);
        }
        self.pages.push((tab, entry, false, page));
        while self.pages.len() > MAX_BFCACHE_PAGES {
            evicted.push(self.pages.remove(0).3);
        }
        evicted
    }

    fn position(&self, tab: u64, entry: u64) -> Option<usize> {
        self.pages
            .iter()
            .position(|(t, e, _, _)| *t == tab && *e == entry)
    }

    /// Take `tab`'s page for `entry`: `Some((ready, page))`.
    fn take(&mut self, tab: u64, entry: u64) -> Option<(bool, T)> {
        let at = self.position(tab, entry)?;
        let (_, _, ready, page) = self.pages.remove(at);
        Some((ready, page))
    }

    /// Keep only the pages `keep` accepts (by tab and entry).
    fn retain(&mut self, mut keep: impl FnMut(u64, u64) -> bool) {
        self.pages.retain(|(tab, entry, _, _)| keep(*tab, *entry));
    }

    fn len(&self) -> usize {
        self.pages.len()
    }
}

/// One tab's live page: the worker thread that holds it and what it
/// last reported.
struct Slot {
    worker: Worker,
    /// The generation of the tab's page the worker holds.
    open: Option<u64>,
    /// The history entry that page shows.
    entry: Option<u64>,
    /// Whether that page committed and takes frames.
    live: bool,
    /// The frame request on the worker, if any.
    pending: Option<FrameKey>,
    /// Inputs the page is still handling.
    handling: u32,
    /// The viewport position the page last reported (user scrolls are sent
    /// only when the entry differs from it).
    reported: (f64, f64),
    /// When the page wants its next frame.
    next_frame: Option<Instant>,
    /// When the last frame was asked for (the page clock's step).
    last_ask: Option<Instant>,
    /// Bumped when the page handled input or asked for a frame (timers,
    /// animation): the same view, new pixels.
    serial: u64,
    /// The last frame asked for, repeated (with a new serial) for
    /// throttled background frames.
    last_key: Option<FrameKey>,
    /// The page's accessibility tree from its last frame, in CSS pixels of
    /// the page area (ADR 0073).
    tree: Option<rustic_a11y::AxTree>,
    /// The focused page field's box in CSS pixels of the viewport, when a
    /// text field has focus (the input method opens there, TD-197).
    editing: Option<(f64, f64, f64, f64)>,
    /// An input method composition into the page is in progress.
    composing: bool,
    /// When the tab was last shown (for discarding).
    used: u64,
    /// The page was last told it is hidden (ADR 0119).
    hidden: bool,
    /// What discarding the page would lose (`BLOCK_*` bits from its last
    /// frame; ADR 0119).
    blockers: u8,
}

impl Slot {
    fn new(worker: Worker) -> Self {
        Self {
            worker,
            open: None,
            entry: None,
            live: false,
            pending: None,
            handling: 0,
            reported: (0.0, 0.0),
            next_frame: None,
            last_ask: None,
            serial: 0,
            last_key: None,
            tree: None,
            editing: None,
            composing: false,
            used: 0,
            hidden: false,
            blockers: 0,
        }
    }

    /// Forget the page (a new one is loading, or none is).
    fn reset(&mut self) {
        self.live = false;
        self.pending = None;
        self.handling = 0;
        self.reported = (0.0, 0.0);
        self.next_frame = None;
        self.last_ask = None;
        self.last_key = None;
        self.tree = None;
        self.editing = None;
        self.composing = false;
        self.hidden = false;
        self.blockers = 0;
    }

    fn busy(&self) -> bool {
        self.open.is_some() && (!self.live || self.pending.is_some() || self.handling > 0)
    }
}

/// The window's content.
pub struct ViewPage {
    browser: Browser,
    /// The strip's last display list and surface (damage repaint).
    strip_cache: chrome::StripCache,
    /// Whether the full-screen notice was up at the last poll.
    notice_up: bool,
    /// Page source text by (tab, generation), for view source and reader
    /// mode.
    sources: HashMap<(u64, u64), Result<String, String>>,
    /// The session text last saved.
    saved_session: String,
    /// Document options for every page (the path removed).
    options: Vec<OsString>,
    /// Live pages by tab: every tab shown recently keeps its page, so
    /// switching back does not load it again (TD-196).
    slots: HashMap<u64, Slot>,
    /// Counts tab switches (for discarding the least recently shown).
    uses: u64,
    shown: HashMap<u64, Shown>,
    /// The last strip drawn: its document, width and scale.
    strip: Option<(String, u32, u64, std::sync::Arc<rustic_raster::Surface>)>,
    /// The page area's height in CSS pixels at the last frame.
    page_height: f64,
    scale: f64,
    /// The strip's width in CSS pixels at the last frame (for clicks).
    strip_width: f64,
    /// Whether the window is shown (hidden windows ask for no frames).
    visible: bool,
    /// An assistive technology asked for the tree: frames fetch it.
    accessible: bool,
    /// It asked before any tree arrived: paint a frame to fetch one.
    tree_wanted: bool,
    /// Pages frozen for back and forward (ADR 0118); `None` with
    /// `--no-bfcache`.
    bfcache: Option<BackForwardCache<Slot>>,
    /// Pages the back/forward cache gave back.
    restored: u64,
    /// The system's memory pressure (ADR 0119).
    pressure: rustic_base::PressureMonitor,
    /// Last pointer coordinates in CSS pixels of the page area.
    hover: Option<(f64, f64)>,
    /// A fixed level instead of the system's (`RUSTIC_TEST_MEMORY_PRESSURE`).
    forced_pressure: Option<rustic_base::MemoryPressure>,
    /// The memory pressure level last acted on.
    pressure_level: rustic_base::MemoryPressure,
    /// Background pages discarded under memory pressure.
    discarded: u64,
    /// Live Zen vertical sidebar state (enabled by default in desktop windows).
    zen_sidebar: crate::zen_shell::LiveSidebarState,
    sidebar_surface: Option<SidebarSurface>,
    first_row: usize,
    dragged: Option<u64>,
    revealed: Option<(u64, usize)>,
    /// Shared wakeup handle registered by `rustic_shell` so page workers wake
    /// the event loop immediately when frames or events arrive.
    waker: SharedWaker,
    /// Pending debounced session save deadline (used to coalesce rapid scroll
    /// ticks off the input path).
    session_flush_at: Option<Instant>,
}

/// Coalesce window for scroll-only session persistence writes.
const SESSION_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(500);

impl Drop for ViewPage {
    fn drop(&mut self) {
        if self.session_flush_at.take().is_some() {
            self.flush_session();
        }
    }
}

struct SidebarSurface {
    state: crate::zen_shell::LiveSidebarState,
    tabs: Vec<crate::zen_shell::LiveSidebarTab>,
    theme: rustic_harness::tokens::ThemeName,
    size: (u32, u32, u64),
    pixels: std::sync::Arc<rustic_raster::Surface>,
}

impl ViewPage {
    fn sidebar_rows(&self) -> usize {
        ((self.page_height / self.browser.ui_scale() - 124. - 48.) / 38.)
            .floor()
            .max(1.) as usize
    }
    fn max_first_row(&self) -> usize {
        (self.browser.workspace_tabs().count() + 1).saturating_sub(self.sidebar_rows())
    }

    /// Construct a `ViewPage` for headless integration testing of the live
    /// desktop window compositor (`Content::chrome`, `Content::sidebar`,
    /// `Content::paint`, `Content::input`).
    pub fn new_headless_for_test(browser: Browser, zen_sidebar_enabled: bool) -> Self {
        let collapsed = browser.collapsed;
        let workspace_index = browser.tab().workspace;
        Self {
            browser,
            options: Vec::new(),
            slots: HashMap::new(),
            uses: 0,
            shown: HashMap::new(),
            strip: None,
            page_height: 800.0,
            scale: 1.0,
            strip_width: 1280.0,
            visible: true,
            accessible: false,
            tree_wanted: false,
            bfcache: None,
            restored: 0,
            pressure: rustic_base::PressureMonitor::default(),
            hover: None,
            forced_pressure: None,
            pressure_level: rustic_base::MemoryPressure::Normal,
            discarded: 0,
            saved_session: String::new(),
            strip_cache: chrome::StripCache::default(),
            notice_up: false,
            sources: HashMap::new(),
            zen_sidebar: crate::zen_shell::LiveSidebarState {
                collapsed,
                workspace_index,
                enabled: zen_sidebar_enabled,
                ..crate::zen_shell::LiveSidebarState::default()
            },
            sidebar_surface: None,
            first_row: 0,
            dragged: None,
            revealed: None,
            waker: SharedWaker::default(),
            session_flush_at: None,
        }
    }

    /// Current live Zen vertical sidebar state.
    pub fn zen_sidebar_state(&self) -> &crate::zen_shell::LiveSidebarState {
        &self.zen_sidebar
    }

    /// Number of currently open tabs in the browser window.
    pub fn tab_count(&self) -> usize {
        self.browser.tabs().len()
    }

    /// Active tab index in the browser window.
    pub fn active_tab_index(&self) -> usize {
        self.browser.active_index()
    }

    /// Active tab target.
    pub fn active_target(&self) -> &Target {
        &self.browser.tab().entry().target
    }

    fn active(&self) -> Option<&Slot> {
        self.slots.get(&self.browser.tab().id)
    }

    fn active_mut(&mut self) -> Option<&mut Slot> {
        let id = self.browser.tab().id;
        self.slots.get_mut(&id)
    }

    /// Whether the active tab's page is live.
    fn live(&self) -> bool {
        self.active().is_some_and(|slot| slot.live)
    }

    fn key(&self, css: (u32, u32), scale: f64) -> FrameKey {
        let tab = self.browser.tab();
        FrameKey {
            tab: tab.id,
            generation: tab.generation,
            css,
            scale,
            zoom: tab.zoom,
            scroll: tab.entry().scroll,
            find: tab
                .find
                .as_ref()
                .filter(|find| !find.field.text().is_empty())
                .map(|find| (find.field.text().to_owned(), find.index)),
            serial: self.active().map_or(0, |slot| slot.serial),
        }
    }

    /// Make sure the active tab's current page is live, drop the pages of
    /// closed tabs and discard the least recently shown beyond
    /// [`MAX_LIVE_PAGES`].
    fn ensure_open(&mut self) {
        let ids: Vec<u64> = self.slots.keys().copied().collect();
        for id in ids {
            if self.browser.tab_by_id(id).is_none() {
                // Dropping the worker's channel closes its page.
                self.slots.remove(&id);
                self.shown.remove(&id);
            }
        }
        let tab = self.browser.tab();
        let (id, generation) = (tab.id, tab.generation);
        // A stopped or failed load (a download, an error) is not retried
        // until the user reloads or navigates (a new generation).
        let stopped = matches!(tab.load, Load::Stopped | Load::Failed(_));
        let target = match &tab.entry().target {
            Target::Blank | Target::Internal(_) | Target::Source(_) | Target::Reader(_) => None,
            Target::File(path) => Some(path.clone().into_os_string()),
            Target::Url(url) => Some(OsString::from(url)),
        };
        self.uses += 1;
        let uses = self.uses;
        if let Some(slot) = self.slots.get_mut(&id) {
            slot.used = uses;
            if slot.open == Some(generation) || stopped {
                return;
            }
        } else if stopped {
            return;
        }
        let entry = self.browser.tab().entry().id;
        if self.restore_or_cache(id, entry, generation, uses) {
            return;
        }
        let Some(target) = target else {
            if let Some(slot) = self.slots.get_mut(&id) {
                if slot.open.take().is_some() {
                    let _ = slot.worker.jobs.send(Job::Close);
                }
                slot.reset();
            }
            return;
        };
        if let std::collections::hash_map::Entry::Vacant(vacant) = self.slots.entry(id) {
            match Worker::start(std::sync::Arc::clone(&self.waker)) {
                Ok(worker) => {
                    let mut slot = Slot::new(worker);
                    slot.used = uses;
                    vacant.insert(slot);
                }
                Err(why) => {
                    self.browser.tab_mut().load = Load::Failed(why);
                    return;
                }
            }
        }
        let mut args = self.options.clone();
        args.extend(["--output".into(), "view.png".into(), "--".into(), target]);
        let job = Job::Open {
            tab: id,
            generation,
            args,
        };
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        if slot.worker.jobs.send(job).is_ok() {
            slot.open = Some(generation);
            slot.entry = Some(entry);
            slot.reset();
            // A page loaded again (back and forward, a discarded tab)
            // starts where its entry was scrolled.
            self.browser.tab_mut().load = Load::Loading;
        }
        // Discard the least recently shown pages beyond the limit.
        while self.slots.len() > MAX_LIVE_PAGES {
            let Some(oldest) = self
                .slots
                .iter()
                .filter(|(slot_id, _)| **slot_id != id)
                .min_by_key(|(_, slot)| (slot.blockers != 0, slot.used))
                .map(|(slot_id, _)| *slot_id)
            else {
                break;
            };
            self.slots.remove(&oldest);
        }
    }

    /// The back/forward cache's part of opening tab `id`'s `entry` at
    /// `generation` (ADR 0118): a live page of another entry is offered to
    /// the cache (it freezes or closes itself), and a frozen page of this
    /// entry becomes the tab's page again. `true` when it did.
    fn restore_or_cache(&mut self, id: u64, entry: u64, generation: u64, uses: u64) -> bool {
        let Some(cache) = self.bfcache.as_mut() else {
            return false;
        };
        let browser = &mut self.browser;
        cache.retain(|tab, entry| {
            browser
                .tab_by_id(tab)
                .is_some_and(|tab| tab.has_entry(entry))
        });
        let leaving = self
            .slots
            .get(&id)
            .is_some_and(|slot| slot.live && slot.entry.is_some_and(|shown| shown != entry));
        if leaving {
            if let Some(slot) = self.slots.remove(&id) {
                let shown = slot.entry.unwrap_or_default();
                if slot.worker.jobs.send(Job::Hide).is_ok() {
                    // Dropping an evicted worker's channel closes its page.
                    drop(cache.insert(id, shown, slot));
                }
            }
        }
        let Some((ready, mut slot)) = cache.take(id, entry) else {
            return false;
        };
        // A page still deciding whether it may be cached is dropped (and
        // closed) and the entry loads again.
        if !ready
            || slot
                .worker
                .jobs
                .send(Job::Show {
                    tab: id,
                    generation,
                })
                .is_err()
        {
            return false;
        }
        slot.reset();
        slot.open = Some(generation);
        slot.entry = Some(entry);
        slot.used = uses;
        // Any page the tab was loading for this entry is closed.
        self.slots.insert(id, slot);
        self.restored += 1;
        self.browser.tab_mut().load = Load::Loading;
        true
    }

    /// Tell each live page whether it is shown (ADR 0119): only the active
    /// tab's page of a shown window is visible; the others get no
    /// animation frames and throttled timers.
    fn sync_visibility(&mut self) {
        let active = self.browser.tab().id;
        let visible = self.visible;
        for (id, slot) in &mut self.slots {
            let hidden = *id != active || !visible;
            if !slot.live || slot.hidden == hidden {
                continue;
            }
            let job = Job::Lifecycle {
                hidden,
                purge: rustic_ipc::protocol::PURGE_NONE,
            };
            if slot.worker.jobs.send(job).is_ok() {
                slot.hidden = hidden;
                slot.handling += 1;
            }
        }
    }

    /// Act on the system's memory pressure (ADR 0119): a new level asks the
    /// background pages to purge (critical: to collect garbage); while it
    /// is critical, background pages that nothing blocks are discarded
    /// (their tabs load again when shown) and the back/forward cache is
    /// emptied.
    fn poll_pressure(&mut self) {
        use rustic_base::MemoryPressure;
        let level = match self.forced_pressure {
            Some(level) => level,
            None => self
                .pressure
                .poll(Instant::now())
                .unwrap_or(self.pressure_level),
        };
        let active = self.browser.tab().id;
        if level != self.pressure_level {
            self.pressure_level = level;
            let purge = match level {
                MemoryPressure::Normal => None,
                MemoryPressure::Moderate => Some(rustic_ipc::protocol::PURGE_MODERATE),
                MemoryPressure::Critical => Some(rustic_ipc::protocol::PURGE_CRITICAL),
            };
            if let Some(purge) = purge {
                for (id, slot) in &mut self.slots {
                    if *id == active || !slot.live {
                        continue;
                    }
                    let job = Job::Lifecycle {
                        hidden: true,
                        purge,
                    };
                    if slot.worker.jobs.send(job).is_ok() {
                        slot.hidden = true;
                        slot.handling += 1;
                    }
                }
            }
        }
        if level != MemoryPressure::Normal {
            self.shown.retain(|id, _| *id == active);
        }
        if level != MemoryPressure::Critical {
            return;
        }
        if let Some(cache) = self.bfcache.as_mut() {
            // Dropping a cached page's worker closes it.
            cache.retain(|_, _| false);
        }
        let discard: Vec<u64> = self
            .slots
            .iter()
            .filter(|(id, slot)| **id != active && slot.live && slot.blockers == 0)
            .map(|(id, _)| *id)
            .collect();
        for id in discard {
            // Dropping the worker's channel closes its page.
            self.slots.remove(&id);
            self.discarded += 1;
        }
    }

    /// Take the back/forward cache's pages' answers: a page that froze is
    /// ready to be restored, one that may not be cached is dropped.
    fn poll_cache(&mut self) {
        let Some(cache) = self.bfcache.as_mut() else {
            return;
        };
        let mut index = 0;
        while index < cache.pages.len() {
            let (_, _, ready, slot) = &mut cache.pages[index];
            let mut keep = true;
            loop {
                match slot.worker.events.try_recv() {
                    Ok(Event::Hidden {
                        blockers: Ok(blockers),
                    }) if blockers.is_empty() => {
                        *ready = true;
                    }
                    Ok(Event::Hidden { blockers }) => {
                        let why = blockers.map_or_else(|error| error, |list| list.join(", "));
                        eprintln!(
                            "rustic view: back/forward cache: page not kept ({})",
                            EscapedText(&why)
                        );
                        keep = false;
                    }
                    Ok(_) => {}
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        keep = false;
                        break;
                    }
                }
            }
            if keep {
                index += 1;
            } else {
                cache.pages.remove(index);
            }
        }
    }

    /// Ask tab `id`'s page for the frame `key`.
    fn request(&mut self, id: u64, key: FrameKey) {
        let tree = self.accessible && id == self.browser.tab().id;
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        let now = Instant::now();
        let elapsed = slot
            .last_ask
            .map_or(0, |at| now.saturating_duration_since(at).as_micros());
        let ask = FrameAsk {
            width: key.css.0,
            height: key.css.1,
            scale: key.scale,
            zoom: key.zoom,
            scroll: (key.scroll != slot.reported).then_some(key.scroll),
            elapsed_us: u64::try_from(elapsed).unwrap_or(u64::MAX),
            find: key
                .find
                .as_ref()
                .map(|(text, index)| (text.clone(), u32::try_from(*index).unwrap_or(u32::MAX))),
        };
        if slot
            .worker
            .jobs
            .send(Job::Frame {
                key: key.clone(),
                ask,
                tree,
            })
            .is_ok()
        {
            slot.pending = Some(key.clone());
            slot.last_key = Some(key);
            slot.last_ask = Some(now);
        }
    }

    fn message(
        &self,
        heading: &str,
        detail: &str,
        size: (u32, u32),
        scale: f64,
    ) -> Result<rustic_raster::Surface, String> {
        let css_height = ((f64::from(size.1) / scale).ceil() as u32).max(1);
        chrome::paint_trusted(
            chrome::message_document_in(heading, detail, &self.browser.theme()),
            size.0,
            css_height,
            scale,
        )
    }

    /// Take one report of tab `id`'s page thread into the browser's state.
    fn take(&mut self, id: u64, event: Event) {
        match event {
            Event::Opened {
                tab,
                generation,
                committed,
            } => {
                let Some(slot) = self.slots.get_mut(&id) else {
                    return;
                };
                if tab != id || slot.open != Some(generation) {
                    return;
                }
                slot.live = true;
                // A page loaded again needs its own first frame.
                slot.serial += 1;
                self.browser.commit(tab, generation, committed);
                self.persist();
            }
            Event::Failed {
                tab,
                generation,
                status,
                failure,
            } => {
                if let Some(slot) = self.slots.get_mut(&id) {
                    if tab == id && slot.open == Some(generation) {
                        slot.open = None;
                        slot.reset();
                    }
                }
                let current = self
                    .browser
                    .tab_by_id(tab)
                    .is_some_and(|t| t.generation == generation);
                if !current {
                    return;
                }
                match failure {
                    Some(broker::Failure::Download { name, saved }) => {
                        let url = self
                            .browser
                            .tab_by_id(tab)
                            .map(|t| t.entry().target.label())
                            .unwrap_or_default();
                        let notice = match &saved {
                            Ok(path) => format!("Downloaded {name} to {path}"),
                            Err(why) if name.is_empty() => format!("Download failed: {why}"),
                            Err(why) => format!("Download of {name} refused: {why}"),
                        };
                        let outcome = match saved {
                            Ok(path) => {
                                // The operating system's mark that this
                                // file came from the web (HAR-08).
                                let marked =
                                    crate::quarantine::mark(std::path::Path::new(&path), &url);
                                if let crate::quarantine::Marked::No(why) = marked {
                                    eprintln!("rustic view: {name} has no quarantine mark: {why}");
                                }
                                rustic_harness::downloads::Outcome::Saved(path)
                            }
                            Err(why) => rustic_harness::downloads::Outcome::Failed(why),
                        };
                        self.browser.record_download(&name, &url, outcome);
                        self.browser.download_finished(tab, notice);
                        self.persist();
                    }
                    Some(broker::Failure::Page(page_error)) => {
                        if let Some(tab) = self.browser.tab_by_id(tab) {
                            tab.load = Load::Failed(page_error.summary());
                            tab.last_error = Some(page_error);
                        }
                    }
                    None => {
                        if let Some(tab) = self.browser.tab_by_id(tab) {
                            let message = format!("the page did not load (status {status})");
                            tab.last_error =
                                Some(crate::error_pages::PageError::from_message(&message));
                            tab.load = Load::Failed(message);
                        }
                    }
                }
            }
            // Only cached pages are asked to hide (`poll_cache`).
            Event::Hidden { .. } => {}
            Event::Handled => {
                if let Some(slot) = self.slots.get_mut(&id) {
                    slot.handling = slot.handling.saturating_sub(1);
                    slot.serial += 1;
                }
            }
            Event::Frame {
                key,
                frame,
                error,
                notes,
                tree,
            } => {
                for note in notes {
                    eprintln!("rustic view: {}", EscapedText(&note));
                }
                let Some(slot) = self.slots.get_mut(&id) else {
                    return;
                };
                if slot.pending.as_ref() == Some(&key) {
                    slot.pending = None;
                }
                if key.tab != id || slot.open != Some(key.generation) {
                    return;
                }
                if let Some(tree) = tree {
                    slot.tree = tree;
                }
                if let Ok(frame) = &frame {
                    slot.blockers = frame.blockers;
                    slot.editing = frame.editing;
                    if slot.editing.is_none() {
                        slot.composing = false;
                    }
                    slot.reported = frame.scroll;
                    slot.next_frame = frame.next_frame.map(|delay| Instant::now() + delay);
                }
                let page_height = self.page_height;
                let Some(tab) = self.browser.tab_by_id(key.tab) else {
                    return;
                };
                if key.generation != tab.generation {
                    return;
                }
                let frame = match frame {
                    Ok(frame) => frame,
                    Err(why) => {
                        tab.last_error = error
                            .or_else(|| Some(crate::error_pages::PageError::from_message(&why)));
                        tab.load = Load::Failed(why);
                        return;
                    }
                };
                let mut key = key;
                // The page clamped (or a script moved) the position; keep it
                // unless the user scrolled again meanwhile.
                if tab.entry().scroll == key.scroll {
                    tab.entry_mut().scroll = frame.scroll;
                }
                key.scroll = frame.scroll;
                if let Some(find) = &mut tab.find {
                    let asked = key
                        .find
                        .as_ref()
                        .map(|(text, index)| (text.as_str(), *index));
                    if asked == Some((find.field.text(), find.index)) {
                        find.result = frame.found.map(|(count, active, top, bottom)| {
                            (count as usize, active as usize, top, bottom)
                        });
                        // Bring the active match into view.
                        if let Some((count, _, top, bottom)) = find.result {
                            let scroll = tab.entry().scroll;
                            if count > 0 && (top < scroll.1 || bottom > scroll.1 + page_height) {
                                tab.entry_mut().scroll.1 =
                                    (top - page_height / 3.0).max(0.0).floor();
                            }
                        }
                    }
                }
                if tab.load == Load::Loading {
                    tab.load = Load::Idle;
                }
                let form_navigate = frame.navigate;
                let tab_id = key.tab;
                self.shown.insert(
                    tab_id,
                    Shown {
                        key,
                        surface: frame.surface,
                    },
                );
                if let Some(url) = form_navigate {
                    if self.browser.tab().id == tab_id {
                        self.browser
                            .apply(crate::browser::Command::Navigate(Target::Url(url)));
                        self.ensure_open();
                    }
                }
            }
        }
    }

    /// Turn the host's input method events into the page's composition
    /// steps: start on the first preedit or a direct commit, update with
    /// each preedit, end with the committed text (or nothing when the
    /// input method is turned off mid-composition).
    fn compose(&mut self, ime: &Ime) {
        let composing = self.active().is_some_and(|slot| slot.composing);
        let mut steps: Vec<(CompositionPhase, String)> = Vec::new();
        let now_composing = match ime {
            Ime::Enabled => composing,
            Ime::Preedit(text, _) => {
                if !composing && text.is_empty() {
                    return;
                }
                if !composing {
                    steps.push((CompositionPhase::Start, String::new()));
                }
                steps.push((CompositionPhase::Update, text.clone()));
                true
            }
            Ime::Commit(text) => {
                if !composing {
                    steps.push((CompositionPhase::Start, String::new()));
                }
                steps.push((CompositionPhase::End, text.clone()));
                false
            }
            Ime::Disabled => {
                if composing {
                    steps.push((CompositionPhase::End, String::new()));
                }
                false
            }
        };
        for (phase, text) in steps {
            self.send_to_page(Job::Compose { phase, text });
        }
        if let Some(slot) = self.active_mut() {
            slot.composing = now_composing;
        }
    }

    /// Keep what changed in the profile: settings, downloads, bookmarks,
    /// history, permissions, and the session after every change, so a
    /// crash loses at most the last input (HAR-09). A private window keeps
    /// nothing (its profile never writes).
    fn persist(&mut self) {
        self.zen_sidebar.workspace_index = self.browser.tab().workspace;
        self.browser.collapsed = self.zen_sidebar.collapsed;
        if self.browser.settings_dirty {
            self.browser.settings_dirty = false;
            let settings = self.browser.settings.clone();
            self.browser.permissions.follow(&settings);
            if let Err(error) = crate::storage::save_settings(&settings) {
                eprintln!("rustic view: cannot save the settings: {error:?}");
            }
        }
        if self.browser.downloads_dirty {
            self.browser.downloads_dirty = false;
            if let Err(error) = crate::storage::save_downloads(&self.browser.downloads) {
                eprintln!("rustic view: cannot save the download list: {error:?}");
            }
        }
        if self.browser.bookmarks_dirty {
            self.browser.bookmarks_dirty = false;
            if let Err(error) = crate::storage::save_bookmarks(&self.browser.bookmarks) {
                eprintln!("rustic view: cannot save the bookmarks: {error:?}");
            }
        }
        if self.browser.history_dirty {
            self.browser.history_dirty = false;
            if let Err(error) = crate::storage::save_history(&self.browser.history) {
                eprintln!("rustic view: cannot save the history: {error:?}");
            }
        }
        if self.browser.permissions.dirty {
            self.browser.permissions.dirty = false;
            if let Err(error) = crate::storage::save_permissions(&self.browser.permissions.store) {
                eprintln!("rustic view: cannot save the site permissions: {error:?}");
            }
        }
        self.run_toolbar_requests();
        if let Some(request) = self.browser.tool_request.take() {
            self.run_tool(request);
            self.browser.downloads_dirty = false;
            if let Err(error) = crate::storage::save_downloads(&self.browser.downloads) {
                eprintln!("rustic view: cannot save the download list: {error:?}");
            }
        }
        if self.browser.zoom_dirty {
            self.browser.zoom_dirty = false;
            if let Err(error) = crate::storage::save_zoom(&self.browser.site_zoom) {
                eprintln!("rustic view: cannot save the site zoom: {error:?}");
            }
        }
        if self.browser.open_private {
            self.browser.open_private = false;
            open_private_window();
        }
        self.session_flush_at = None;
        self.flush_session();
    }

    /// Schedule a debounced session save for rapid scroll updates without
    /// hitting disk synchronously on every wheel/touchpad tick.
    fn persist_scroll(&mut self) {
        self.zen_sidebar.workspace_index = self.browser.tab().workspace;
        self.browser.collapsed = self.zen_sidebar.collapsed;
        self.session_flush_at = Some(Instant::now() + SESSION_DEBOUNCE);
    }

    fn flush_session(&mut self) {
        let session = self.browser.session().to_text();
        if session != self.saved_session {
            match crate::storage::save_session(&session) {
                Ok(()) => self.saved_session = session,
                Err(error) => eprintln!("rustic view: cannot save the session: {error:?}"),
            }
        }
    }

    /// The source text of `target`, read once per tab load: a file is read
    /// here; a network page comes from `rustic page-source` in its own
    /// process with this window's grants.
    fn page_source(&mut self, key: (u64, u64), target: &Target) -> Result<String, String> {
        if let Some(cached) = self.sources.get(&key) {
            return cached.clone();
        }
        let read = match target {
            Target::File(path) => std::fs::read(path)
                .map(|bytes| crate::reader::decode(&bytes, None))
                .map_err(|e| e.to_string()),
            Target::Url(url) => std::env::current_exe()
                .map_err(|e| e.to_string())
                .and_then(|exe| {
                    let mut command = std::process::Command::new(exe);
                    if crate::network::browser_window_uses_public_web() {
                        command.arg("--allow-remote");
                    }
                    command
                        .arg("page-source")
                        .args(&self.options)
                        .arg("--")
                        .arg(url)
                        .stdin(std::process::Stdio::null())
                        .output()
                        .map_err(|e| e.to_string())
                })
                .and_then(|output| {
                    if output.status.success() {
                        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
                    } else {
                        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
                    }
                }),
            _ => Err("there is no source".to_owned()),
        };
        if self.sources.len() >= 16 {
            self.sources.clear();
        }
        self.sources.insert(key, read.clone());
        read
    }

    /// The folder prints and saved pages go to: the download folder
    /// setting, else `--download-dir`, else the system's Downloads.
    fn save_folder(&self) -> Option<PathBuf> {
        if let Some(dir) = self
            .browser
            .settings
            .text("downloads.directory")
            .filter(|d| !d.is_empty())
        {
            return Some(PathBuf::from(dir));
        }
        if let Some(dir) = crate::network::download_dir() {
            return Some(dir);
        }
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
        let dir = PathBuf::from(home).join("Downloads");
        dir.is_dir().then_some(dir)
    }

    /// A free name in `dir`: `stem.ext`, else `stem (n).ext`.
    fn free_name(dir: &Path, stem: &str, extension: &str) -> PathBuf {
        let stem: String = stem
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' {
                    c
                } else {
                    '_'
                }
            })
            .take(80)
            .collect();
        let stem = if stem.trim_matches(['.', '_']).is_empty() {
            "page".to_owned()
        } else {
            stem
        };
        (0..1000)
            .map(|n| {
                if n == 0 {
                    dir.join(format!("{stem}.{extension}"))
                } else {
                    dir.join(format!("{stem} ({n}).{extension}"))
                }
            })
            .find(|p| !p.exists())
            .unwrap_or_else(|| dir.join(format!("{stem}.{extension}")))
    }

    /// Carry out a print or save the browser asked for; the result joins
    /// the download list.
    fn run_tool(&mut self, request: crate::browser::ToolRequest) {
        use crate::browser::ToolRequest;
        let (target, print) = match request {
            ToolRequest::Print(target) => (target, true),
            ToolRequest::Save(target) => (target, false),
        };
        let label = target.label();
        let stem = label
            .trim_end_matches('/')
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("page")
            .trim_end_matches(".html")
            .trim_end_matches(".htm")
            .to_owned();
        let Some(dir) = self.save_folder() else {
            self.browser.record_download(
                &stem,
                &label,
                rustic_harness::downloads::Outcome::Failed(
                    "choose a download folder in settings first".to_owned(),
                ),
            );
            return;
        };
        let file = Self::free_name(&dir, &stem, if print { "pdf" } else { "html" });
        let name = file
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let result = if print {
            let source: OsString = match &target {
                Target::File(path) => path.clone().into_os_string(),
                other => OsString::from(other.label()),
            };
            std::env::current_exe()
                .map_err(|e| e.to_string())
                .and_then(|exe| {
                    let mut command = std::process::Command::new(exe);
                    if matches!(target, Target::Url(_))
                        && crate::network::browser_window_uses_public_web()
                    {
                        command.arg("--allow-remote");
                    }
                    command
                        .arg("print")
                        .arg("--output")
                        .arg(&file)
                        .args(&self.options)
                        .arg("--")
                        .arg(source)
                        .stdin(std::process::Stdio::null())
                        .output()
                        .map_err(|e| e.to_string())
                })
                .and_then(|output| {
                    if output.status.success() && file.is_file() {
                        Ok(())
                    } else {
                        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
                    }
                })
        } else {
            let key = (u64::MAX, self.uses);
            self.page_source(key, &target)
                .and_then(|text| std::fs::write(&file, text).map_err(|e| e.to_string()))
        };
        let outcome = match result {
            Ok(()) => {
                let _ = crate::quarantine::mark(&file, &label);
                rustic_harness::downloads::Outcome::Saved(file.to_string_lossy().into_owned())
            }
            Err(why) => rustic_harness::downloads::Outcome::Failed(why),
        };
        self.browser.record_download(&name, &label, outcome);
    }

    /// Give the browser the Shields state and extension actions of the
    /// active page (HAR-11), from the filtering engine and extension host.
    fn refresh_toolbar(&mut self) {
        let host = self.browser.shields_host();
        let engine = crate::network::blocker();
        self.browser.shields_info = Some(match &engine {
            Some(engine) => chrome::ShieldsView {
                blocked: if host.is_empty() {
                    0
                } else {
                    engine.blocked_on(&host)
                },
                up: engine.settings().enabled && !engine.rules().is_trusted(&host),
                available: true,
                host,
            },
            None => chrome::ShieldsView {
                host,
                blocked: 0,
                up: false,
                available: false,
            },
        });
        self.browser.shields_page = match &engine {
            Some(engine) => crate::tool_pages::ShieldsPage {
                available: true,
                blocked_total: engine.with_logger(|logger| logger.blocked_total()),
                trusted: engine.rules().trusted().map(str::to_owned).collect(),
            },
            None => crate::tool_pages::ShieldsPage::default(),
        };
        let tab = self.browser.tab().id;
        self.browser.extension_actions = crate::network::extension_toolbar_actions(tab)
            .into_iter()
            .filter(|action| action.visible)
            .map(|action| (action.name, action.badge_text))
            .collect();
    }

    /// Carry out what the toolbar's panels and pages asked for.
    fn run_toolbar_requests(&mut self) {
        if let Some(host) = self.browser.shields_toggle.take() {
            if let Some(engine) = crate::network::blocker() {
                let mut rules = engine.rules();
                if rules.is_trusted(&host) {
                    rules.untrust(&host);
                } else {
                    rules.trust(&host);
                }
                engine.set_rules(rules);
            }
        }
        if let Some(host) = self.browser.shields_untrust.take() {
            if let Some(engine) = crate::network::blocker() {
                let mut rules = engine.rules();
                rules.untrust(&host);
                engine.set_rules(rules);
            }
        }
        if let Some(index) = self.browser.extension_click.take() {
            let tab = self.browser.tab().id;
            let actions = crate::network::extension_toolbar_actions(tab);
            let url = self.browser.tab().committed.clone();
            if let (Some(action), Some(url)) =
                (actions.into_iter().filter(|a| a.visible).nth(index), url)
            {
                if let Err(why) =
                    crate::network::extension_click_action(&action.extension, tab, &url)
                {
                    eprintln!("rustic view: extension action: {why}");
                }
            }
        }
        if self.browser.make_default {
            self.browser.make_default = false;
            self.browser.download = Some(match crate::tool_pages::make_default() {
                Ok(said) => said,
                Err(why) => format!("Rustic could not be made the default browser: {why}"),
            });
        }
        self.refresh_toolbar();
    }

    /// Hand a click or key the browser left to the active page.
    fn send_to_page(&mut self, job: Job) {
        if let Some(slot) = self.active_mut() {
            if slot.live && slot.worker.jobs.send(job).is_ok() {
                slot.handling += 1;
            }
        }
    }

    /// Dispatch an interactive click or key to the active page, coalescing
    /// it with an immediate frame paint in one worker/IPC turn whenever the
    /// page is already live, idle, and has a previous frame size/scale.
    fn send_interactive_to_page(&mut self, input: rustic_ipc::protocol::PageInput, fallback: Job) {
        let tab = self.browser.tab();
        let tab_id = tab.id;
        let stopped = tab.load == Load::Stopped;
        let generation = tab.generation;
        let prev_view = self
            .shown
            .get(&tab_id)
            .filter(|shown| shown.key.generation == generation)
            .map(|shown| (shown.key.css, shown.key.scale));
        let can_coalesce = !stopped
            && prev_view.is_some()
            && self
                .slots
                .get(&tab_id)
                .is_some_and(|slot| slot.live && slot.pending.is_none() && slot.handling == 0);
        if can_coalesce {
            let (css, scale) = prev_view.expect("checked above");
            if let Some(slot) = self.slots.get_mut(&tab_id) {
                slot.serial += 1;
            }
            let key = self.key(css, scale);
            let tree = self.accessible;
            if let Some(slot) = self.slots.get_mut(&tab_id) {
                let now = Instant::now();
                let elapsed = slot
                    .last_ask
                    .map_or(0, |at| now.saturating_duration_since(at).as_micros());
                let ask = FrameAsk {
                    width: key.css.0,
                    height: key.css.1,
                    scale: key.scale,
                    zoom: key.zoom,
                    scroll: (key.scroll != slot.reported).then_some(key.scroll),
                    elapsed_us: u64::try_from(elapsed).unwrap_or(u64::MAX),
                    find: key.find.as_ref().map(|(text, index)| {
                        (text.clone(), u32::try_from(*index).unwrap_or(u32::MAX))
                    }),
                };
                if slot
                    .worker
                    .jobs
                    .send(Job::InputAndFrame {
                        input: Box::new(input),
                        key: Box::new(key.clone()),
                        ask: Box::new(ask),
                        tree,
                    })
                    .is_ok()
                {
                    slot.pending = Some(key);
                    slot.last_ask = Some(now);
                    slot.next_frame = None;
                    return;
                }
            }
        }
        self.send_to_page(fallback);
    }
}

impl rustic_shell::Content for ViewPage {
    fn paint(&mut self, size: (u32, u32), scale: f64) -> Result<Painted, String> {
        let scale = rustic_shell::usable_scale(scale);
        self.scale = scale;
        let css = |device: u32| ((f64::from(device) / scale).round() as u32).clamp(1, 16_384);
        let css_size = (css(size.0), css(size.1));
        self.page_height = f64::from(css_size.1);
        self.ensure_open();
        let tab = self.browser.tab();
        match (&tab.load, &tab.entry().target) {
            (Load::Failed(why), target) => {
                let css_height = ((f64::from(size.1) / scale).ceil() as u32).max(1);
                let error = tab
                    .last_error
                    .clone()
                    .unwrap_or_else(|| crate::error_pages::PageError::from_message(why));
                let html = crate::tool_pages::render_error_page(
                    &target.label(),
                    &error,
                    f64::from(css_size.0),
                    f64::from(css_height),
                    &self.browser.theme(),
                );
                return Ok(Painted {
                    surface: std::sync::Arc::new(chrome::paint_trusted(
                        html, size.0, css_height, scale,
                    )?),
                    settled: true,
                });
            }
            (_, Target::Source(inner) | Target::Reader(inner)) => {
                let reader = matches!(tab.entry().target, Target::Reader(_));
                let inner = (**inner).clone();
                let key = (tab.id, tab.generation);
                let scroll = tab.entry().scroll.1;
                let css_height = ((f64::from(size.1) / scale).ceil() as u32).max(1);
                let source = self.page_source(key, &inner);
                let theme = self.browser.theme();
                let html = match source {
                    Err(why) => chrome::message_document_in(
                        "The source could not be read",
                        &format!("{}\n\n{why}", inner.label()),
                        &theme,
                    ),
                    Ok(text) if reader => match crate::reader::extract(text.as_bytes()) {
                        Some(article) => crate::reader::reader_document(
                            &article,
                            f64::from(css_size.0),
                            scroll,
                            &theme,
                        ),
                        None => chrome::message_document_in(
                            "This page has no article to read",
                            "Reader mode shows the main text of articles and posts.",
                            &theme,
                        ),
                    },
                    Ok(text) => {
                        crate::reader::source_document(&text, &inner.label(), scroll, &theme)
                    }
                };
                return Ok(Painted {
                    surface: std::sync::Arc::new(chrome::paint_trusted(
                        html, size.0, css_height, scale,
                    )?),
                    settled: true,
                });
            }
            (_, Target::Internal(_)) => {
                let css_height = ((f64::from(size.1) / scale).ceil() as u32).max(1);
                let html = self
                    .browser
                    .internal_document(f64::from(css_size.0), f64::from(css_height));
                return Ok(Painted {
                    surface: std::sync::Arc::new(chrome::paint_trusted(
                        html, size.0, css_height, scale,
                    )?),
                    settled: true,
                });
            }
            (_, Target::Blank) => {
                let css_height = ((f64::from(size.1) / scale).ceil() as u32).max(1);
                let active_theme = self.browser.theme();
                let (os_dark, os_hc) = match active_theme.name() {
                    rustic_harness::tokens::ThemeName::Dark => (true, false),
                    rustic_harness::tokens::ThemeName::Light => (false, false),
                    rustic_harness::tokens::ThemeName::HighContrast => (true, true),
                };
                let ui_theme =
                    rustic_harness::ui_theme::ThemeController::new(os_dark, os_hc, None, false);
                let html = crate::zen_shell::render_new_tab_html(
                    ui_theme.theme(),
                    &rustic_harness::ui_tabs_and_modes::NewTabConfig::default(),
                    None,
                );
                return Ok(Painted {
                    surface: std::sync::Arc::new(chrome::paint_trusted(
                        html, size.0, css_height, scale,
                    )?),
                    settled: true,
                });
            }
            _ => {}
        }
        let key = self.key(css_size, scale);
        let current = self
            .shown
            .get(&key.tab)
            .is_some_and(|shown| shown.key == key);
        let stopped = tab.load == Load::Stopped;
        let (live, pending, handling) = self.active().map_or((false, false, 0), |slot| {
            (slot.live, slot.pending.is_some(), slot.handling)
        });
        if live && !current && !stopped && !pending {
            self.request(key.tab, key.clone());
        }
        let pending = self.active().is_some_and(|slot| slot.pending.is_some());
        let settled = stopped
            || (current && !pending && handling == 0 && self.browser.tab().load == Load::Idle);
        let surface = match self.shown.get(&key.tab) {
            Some(shown) => std::sync::Arc::clone(&shown.surface),
            None if stopped => {
                let label = self.browser.tab().entry().target.label();
                std::sync::Arc::new(self.message("Stopped", &label, size, scale)?)
            }
            None => std::sync::Arc::new(
                rustic_raster::Surface::new(size.0, size.1, rustic_raster::RasterLimits::default())
                    .map_err(|_| "cannot size the page".to_owned())?,
            ),
        };
        Ok(Painted { surface, settled })
    }

    fn chrome_height(&self) -> f64 {
        if !self.browser.strip_shown() {
            return 0.0;
        }
        f64::from(self.browser.with_strip(chrome::strip_height)) * self.browser.ui_scale()
    }

    fn fullscreen(&self) -> bool {
        self.browser.fullscreen
    }

    fn chrome_accessibility(&self) -> Vec<rustic_shell::ChromeNode> {
        if !self.browser.strip_shown() {
            return Vec::new();
        }
        let ui = self.browser.ui_scale();
        let mut nodes: Vec<_> = self
            .browser
            .accessible_strip(self.strip_width)
            .into_iter()
            .map(|mut node| {
                let (x, y, w, h) = node.bounds;
                node.bounds = (x * ui, y * ui, w * ui, h * ui);
                node
            })
            .collect();
        let width = self.zen_sidebar.width_css();
        if width > 0.0 {
            use rustic_shell::{ChromeNode, ChromeRole};
            let mut add = |role, label, x: f64, y: f64, w: f64, h: f64| {
                nodes.push(ChromeNode {
                    role,
                    label,
                    bounds: (x * ui, self.chrome_height() + y * ui, w * ui, h * ui),
                    focused: false,
                })
            };
            add(
                ChromeRole::Button,
                if self.zen_sidebar.collapsed {
                    "Expand sidebar"
                } else {
                    "Collapse sidebar"
                }
                .into(),
                8.,
                8.,
                width - 16.,
                32.,
            );
            let spaces = crate::zen_shell::LIVE_WORKSPACES;
            if self.zen_sidebar.collapsed {
                add(
                    ChromeRole::Button,
                    "Next workspace".into(),
                    8.,
                    46.,
                    width - 16.,
                    28.,
                );
            } else {
                let w = (width - 16.) / spaces.len() as f64;
                for (i, (name, _)) in spaces.iter().enumerate() {
                    add(
                        ChromeRole::Tab(i == self.browser.tab().workspace),
                        format!("{name} workspace"),
                        8. + w * i as f64,
                        46.,
                        w,
                        28.,
                    );
                }
            }
            let mut y = 124.;
            for (_, tab) in self.browser.workspace_tabs().skip(self.first_row) {
                if y + 36. > self.page_height / ui - 44. {
                    break;
                }
                add(
                    ChromeRole::Tab(tab.id == self.browser.tab().id),
                    tab.title(),
                    8.,
                    y,
                    width - 16.,
                    36.,
                );
                y += 38.;
            }
            if y + 36. <= self.page_height / ui - 44. {
                add(
                    ChromeRole::Button,
                    "New tab".into(),
                    8.,
                    y,
                    width - 16.,
                    36.,
                );
            }
        }
        nodes
    }

    fn chrome(
        &mut self,
        width: u32,
        scale: f64,
    ) -> Result<Option<std::sync::Arc<rustic_raster::Surface>>, String> {
        if !self.browser.strip_shown() {
            return Ok(None);
        }
        self.refresh_toolbar();
        // The strip is drawn at the UI scale on top of the display's.
        let scale = rustic_shell::usable_scale(scale * self.browser.ui_scale());
        self.strip_width = (f64::from(width) / scale).floor();
        let css_width = (self.strip_width as u32).max(1);
        let html = self
            .browser
            .with_strip(|strip| chrome::document(strip, css_width));
        if let Some((cached, w, s, surface)) = &self.strip {
            if *cached == html && *w == width && *s == scale.to_bits() {
                return Ok(Some(std::sync::Arc::clone(surface)));
            }
        }
        let height = self.browser.with_strip(chrome::strip_height);
        let surface = self
            .strip_cache
            .paint_arc(html.clone(), width, height, scale)?;
        self.strip = Some((
            html,
            width,
            scale.to_bits(),
            std::sync::Arc::clone(&surface),
        ));
        Ok(Some(surface))
    }

    fn sidebar_width(&self) -> f64 {
        if !self.browser.strip_shown() {
            return 0.0;
        }
        self.zen_sidebar.width_css() * self.browser.ui_scale()
    }

    fn sidebar(
        &mut self,
        width: u32,
        height: u32,
        scale: f64,
    ) -> Result<Option<std::sync::Arc<rustic_raster::Surface>>, String> {
        if !self.browser.strip_shown() || self.zen_sidebar.width_css() <= 0.0 {
            return Ok(None);
        }
        let eff_scale = rustic_shell::usable_scale(scale * self.browser.ui_scale());
        let css_height = ((f64::from(height) / eff_scale).ceil() as u32).max(1);
        let active_theme = self.browser.theme();
        let (os_dark, os_hc) = match active_theme.name() {
            rustic_harness::tokens::ThemeName::Dark => (true, false),
            rustic_harness::tokens::ThemeName::Light => (false, false),
            rustic_harness::tokens::ThemeName::HighContrast => (true, true),
        };
        let active_id = self.browser.tab().id;
        let active_row = self
            .browser
            .workspace_tabs()
            .position(|(_, tab)| tab.id == active_id)
            .unwrap_or(0);
        let capacity = self.sidebar_rows();
        if self.revealed != Some((active_id, active_row))
            || self
                .sidebar_surface
                .as_ref()
                .is_none_or(|c| c.size.1 != height || c.size.2 != eff_scale.to_bits())
        {
            self.first_row = self
                .first_row
                .min(active_row)
                .max((active_row + 1).saturating_sub(capacity));
            self.revealed = Some((active_id, active_row));
        }
        self.first_row = self.first_row.min(self.max_first_row());
        let tabs: Vec<crate::zen_shell::LiveSidebarTab> = self
            .browser
            .workspace_tabs()
            .skip(self.first_row)
            .map(|(index, tab)| {
                let mut lbl = tab.title();
                if tab.pinned {
                    lbl.insert_str(0, "★ ");
                }
                match tab.load {
                    Load::Loading => lbl.insert_str(0, "… "),
                    Load::Failed(_) => lbl.insert_str(0, "! "),
                    _ => {}
                }
                let title = if lbl.trim().is_empty() {
                    "New Tab".to_owned()
                } else {
                    lbl
                };
                crate::zen_shell::LiveSidebarTab {
                    index,
                    title,
                    active: tab.id == active_id,
                }
            })
            .collect();
        let size = (width, height, eff_scale.to_bits());
        if let Some(cached) = &self.sidebar_surface {
            if cached.state == self.zen_sidebar
                && cached.tabs == tabs
                && cached.theme == active_theme.name()
                && cached.size == size
            {
                return Ok(Some(cached.pixels.clone()));
            }
        }
        let ui_theme = rustic_harness::ui_theme::ThemeController::new(os_dark, os_hc, None, false);
        let html = crate::zen_shell::render_live_sidebar_html(
            ui_theme.theme(),
            &self.zen_sidebar,
            &tabs,
            css_height,
        );
        let surface =
            std::sync::Arc::new(chrome::paint_trusted(html, width, css_height, eff_scale)?);
        self.sidebar_surface = Some(SidebarSurface {
            state: self.zen_sidebar.clone(),
            tabs,
            theme: active_theme.name(),
            size,
            pixels: surface.clone(),
        });
        Ok(Some(surface))
    }

    fn input(&mut self, input: &Input) -> Response {
        if let Input::Key(Key::Character(c @ '1'..='5'), mods) = input {
            if self.zen_sidebar.enabled && mods.command() && mods.shift && !mods.alt {
                self.browser.select_workspace(*c as usize - '1' as usize);
                self.persist();
                return Response::REDRAW;
            }
        }
        if let Input::Key(key @ (Key::Up | Key::Down), mods) = input {
            if self.zen_sidebar.enabled && mods.command() && mods.shift && !mods.alt {
                let row = self.browser.workspace_row();
                self.browser.move_active(if *key == Key::Up {
                    row.saturating_sub(1)
                } else {
                    row + 1
                });
                self.persist();
                return Response::REDRAW;
            }
        }
        if let Input::SidebarDrop(pos) = input {
            let id = self.dragged.take();
            if let Some((x, y)) = pos {
                let ui = self.browser.ui_scale();
                if id == Some(self.browser.tab().id) {
                    if let Some(crate::zen_shell::LiveSidebarAction::SelectTab(row)) =
                        crate::zen_shell::hit_test_live_sidebar(
                            &self.zen_sidebar,
                            self.browser
                                .workspace_tabs()
                                .count()
                                .saturating_sub(self.first_row),
                            x / ui,
                            y / ui,
                            self.page_height / ui,
                        )
                    {
                        if row + self.first_row != self.browser.workspace_row() {
                            self.browser.move_active(row + self.first_row);
                            self.persist();
                            return Response::REDRAW;
                        }
                    }
                }
            }
            return Response::HANDLED;
        }
        if let Input::SidebarScroll(scroll) = input {
            let delta = match scroll {
                rustic_shell::ScrollInput::Lines(_, y)
                | rustic_shell::ScrollInput::Pixels(_, y) => *y,
                _ => 0.,
            };
            if delta < 0. {
                self.first_row = (self.first_row + 1).min(self.max_first_row());
            }
            if delta > 0. {
                self.first_row = self.first_row.saturating_sub(1);
            }
            return Response::REDRAW;
        }
        if let Input::SidebarClick(x, y) | Input::SidebarMiddleClick(x, y) = input {
            let ui = self.browser.ui_scale();
            self.dragged = None;
            let sx = *x / ui;
            let sy = *y / ui;
            let height_css = (self.page_height / ui).max(200.0);
            if let Some(action) = crate::zen_shell::hit_test_live_sidebar(
                &self.zen_sidebar,
                self.browser
                    .workspace_tabs()
                    .count()
                    .saturating_sub(self.first_row),
                sx,
                sy,
                height_css,
            ) {
                use crate::browser::Command;
                use crate::zen_shell::LiveSidebarAction;
                use rustic_harness::omnibox::InternalPage;
                if matches!(input, Input::SidebarMiddleClick(..)) {
                    if let LiveSidebarAction::SelectTab(row) = action {
                        let index = self
                            .browser
                            .workspace_tabs()
                            .nth(row + self.first_row)
                            .map(|(i, _)| i);
                        if let Some(index) = index {
                            let effect = self.browser.apply(Command::CloseTab(Some(index)));
                            self.persist();
                            return Response {
                                close: effect.close,
                                ..Response::REDRAW
                            };
                        }
                    }
                    return Response::HANDLED;
                }
                match action {
                    LiveSidebarAction::ToggleCollapse => {
                        self.zen_sidebar.collapsed = !self.zen_sidebar.collapsed;
                    }
                    LiveSidebarAction::SelectWorkspace(ws) => {
                        self.browser.select_workspace(ws);
                    }
                    LiveSidebarAction::NavigateEssential(url_str) => {
                        let _ = self
                            .browser
                            .apply(Command::Navigate(Target::Url(url_str.to_owned())));
                    }
                    LiveSidebarAction::SelectTab(idx) => {
                        let id = self
                            .browser
                            .workspace_tabs()
                            .nth(idx + self.first_row)
                            .map(|(_, tab)| tab.id);
                        if let Some(id) = id {
                            self.browser.select_id(id);
                            self.dragged = Some(id);
                        }
                    }
                    LiveSidebarAction::NewTab => {
                        let _ = self.browser.apply(Command::NewTab);
                    }
                    LiveSidebarAction::OpenBookmarks => {
                        let _ = self
                            .browser
                            .apply(Command::OpenPage(InternalPage::Bookmarks));
                    }
                    LiveSidebarAction::OpenHistory => {
                        let _ = self.browser.apply(Command::OpenPage(InternalPage::History));
                    }
                    LiveSidebarAction::OpenDownloads => {
                        let _ = self
                            .browser
                            .apply(Command::OpenPage(InternalPage::Downloads));
                    }
                    LiveSidebarAction::OpenSettings => {
                        let _ = self
                            .browser
                            .apply(Command::OpenPage(InternalPage::Settings));
                    }
                }
                self.persist();
                return Response::REDRAW;
            }
            return Response::HANDLED;
        }
        if let Input::PageHover(x, y) = input {
            self.hover = Some((*x, *y));
            return Response::UNHANDLED;
        }
        if let Input::Scroll(scroll) = input {
            if self.browser.focus() == Focus::Page
                && self.browser.scroll(scroll, self.scale, self.page_height)
            {
                self.persist_scroll();
                return Response::REDRAW;
            }
            return Response::HANDLED;
        }
        // Strip clicks arrive in window CSS pixels; the strip's own are
        // larger by the UI scale.
        let ui = self.browser.ui_scale();
        let scaled;
        let to_browser = match input {
            Input::ChromeClick(x, y) if ui != 1.0 => {
                scaled = Input::ChromeClick(x / ui, y / ui);
                &scaled
            }
            other => other,
        };
        let (response, _) = self.browser.input(to_browser, self.strip_width);
        self.persist();
        if response.handled || self.browser.focus() != Focus::Page {
            return response;
        }
        // What the browser left goes to the page (TD-182 input routing).
        let editing = self
            .active()
            .is_some_and(|slot| slot.live && slot.editing.is_some());
        match input {
            Input::PageClick(x, y, modifiers) => {
                let bits = modifier_bits(*modifiers);
                self.send_interactive_to_page(
                    rustic_ipc::protocol::PageInput::Click {
                        x: *x,
                        y: *y,
                        modifiers: bits,
                    },
                    Job::Click {
                        x: *x,
                        y: *y,
                        modifiers: bits,
                    },
                );
            }
            Input::PageMiddleClick(x, y, modifiers) => {
                // Middle-clicking a link opens it in a new tab (same as Ctrl+Click).
                let mut m = *modifiers;
                m.ctrl = true;
                let bits = modifier_bits(m);
                self.send_interactive_to_page(
                    rustic_ipc::protocol::PageInput::Click {
                        x: *x,
                        y: *y,
                        modifiers: bits,
                    },
                    Job::Click {
                        x: *x,
                        y: *y,
                        modifiers: bits,
                    },
                );
            }
            Input::Key(key, modifiers) => {
                if let Some((key, code)) = dom_key(key, *modifiers) {
                    let bits = modifier_bits(*modifiers);
                    self.send_interactive_to_page(
                        rustic_ipc::protocol::PageInput::KeyPress {
                            key: key.clone(),
                            code: code.clone(),
                            repeat: false,
                            modifiers: bits,
                        },
                        Job::Key {
                            key,
                            code,
                            modifiers: bits,
                        },
                    );
                    // Keys typed into a page field edit it; they do not
                    // also scroll the page.
                    if editing {
                        return Response::HANDLED;
                    }
                }
            }
            // An input method composes into the focused page field
            // (TD-197); typed text arrives as key presses instead.
            Input::Ime(ime) if editing => {
                self.compose(ime);
                return Response::HANDLED;
            }
            _ => {}
        }
        response
    }

    fn cursor(&self) -> rustic_shell::CursorShape {
        let Some((hx, hy)) = self.hover else {
            return rustic_shell::CursorShape::Default;
        };
        let Some(slot) = self.active() else {
            return rustic_shell::CursorShape::Default;
        };
        if let Some((x, y, w, h)) = slot.editing {
            if hx >= x && hx <= x + w && hy >= y && hy <= y + h {
                return rustic_shell::CursorShape::Text;
            }
        }
        if let Some(tree) = &slot.tree {
            for node in tree.nodes.iter().rev() {
                let Some(bounds) = node.bounds else {
                    continue;
                };
                if hx >= bounds.x
                    && hx <= bounds.x + bounds.width
                    && hy >= bounds.y
                    && hy <= bounds.y + bounds.height
                {
                    match node.role {
                        rustic_a11y::Role::Link
                        | rustic_a11y::Role::Button
                        | rustic_a11y::Role::CheckBox
                        | rustic_a11y::Role::RadioButton => {
                            return rustic_shell::CursorShape::Pointer;
                        }
                        rustic_a11y::Role::TextInput
                        | rustic_a11y::Role::SearchBox
                        | rustic_a11y::Role::ComboBox => {
                            return rustic_shell::CursorShape::Text;
                        }
                        _ => {}
                    }
                }
            }
        }
        rustic_shell::CursorShape::Default
    }

    fn lifecycle(&mut self, event: Lifecycle) -> bool {
        match event {
            Lifecycle::Resized { scale, .. } => {
                self.scale = rustic_shell::usable_scale(scale);
                true
            }
            // A hidden window asks for no frames: timers keep their
            // deadlines and run on the next frame after it is shown.
            Lifecycle::Visible(visible) => {
                self.visible = visible;
                visible
            }
            Lifecycle::Focused(_) => false,
        }
    }

    fn set_waker(&mut self, waker: rustic_shell::Waker) {
        *self.waker.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
    }

    fn waker_driven(&self) -> bool {
        true
    }

    fn next_wake(&self) -> Option<Instant> {
        let mut earliest = self.session_flush_at;
        if self.visible {
            for slot in self.slots.values() {
                if let Some(at) = slot.next_frame {
                    earliest = Some(earliest.map_or(at, |cur| cur.min(at)));
                }
            }
        }
        if self.notice_up || self.browser.fullscreen_notice() {
            let notice_check = Instant::now() + std::time::Duration::from_millis(100);
            earliest = Some(earliest.map_or(notice_check, |cur| cur.min(notice_check)));
        }
        earliest
    }

    fn busy(&self) -> bool {
        let active = self.browser.tab().id;
        self.active().is_some_and(Slot::busy)
            || self
                .bfcache
                .as_ref()
                .is_some_and(|cache| cache.pages.iter().any(|(_, _, ready, _)| !ready))
            || (self.visible && self.slots.values().any(|slot| slot.next_frame.is_some()))
            || self
                .slots
                .iter()
                .any(|(id, slot)| *id != active && slot.busy())
            || (self.tree_wanted && self.live())
    }

    fn poll(&mut self) -> bool {
        if let Some(flush_at) = self.session_flush_at {
            if Instant::now() >= flush_at {
                self.session_flush_at = None;
                self.flush_session();
            }
        }
        // The full-screen notice ends: draw without the strip.
        if self.browser.fullscreen && !self.browser.strip_shown() && self.notice_up {
            self.notice_up = false;
            return true;
        }
        self.notice_up = self.browser.fullscreen_notice();
        self.poll_cache();
        self.poll_pressure();
        self.sync_visibility();
        let active = self.browser.tab().id;
        let mut changed = false;
        let mut events = Vec::new();
        for (id, slot) in &mut self.slots {
            loop {
                match slot.worker.events.try_recv() {
                    Ok(event) => events.push((*id, event)),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        slot.pending = None;
                        slot.open = None;
                        break;
                    }
                }
            }
        }
        for (id, event) in events {
            // A background page's reports change what its tab shows, not
            // the window.
            changed |= id == active;
            self.take(id, event);
        }
        // The first tree comes with a new frame of the page.
        if self.tree_wanted && self.live() {
            self.tree_wanted = false;
            if let Some(slot) = self.active_mut() {
                slot.serial += 1;
            }
            changed = true;
        }
        if !self.visible {
            return changed;
        }
        let now = Instant::now();
        if let Some(slot) = self.active_mut() {
            if slot.next_frame.is_some_and(|at| now >= at) {
                slot.next_frame = None;
                slot.serial += 1;
                changed = true;
            }
        }
        // Background pages run their timers and animations throttled.
        let due: Vec<(u64, FrameKey)> = self
            .slots
            .iter_mut()
            .filter(|(id, slot)| {
                **id != active
                    && slot.live
                    && slot.pending.is_none()
                    && slot.next_frame.is_some_and(|at| now >= at)
                    && slot
                        .last_ask
                        .is_none_or(|at| now.saturating_duration_since(at) >= BACKGROUND_FRAME)
            })
            .filter_map(|(id, slot)| {
                slot.next_frame = None;
                slot.serial += 1;
                let key = slot.last_key.clone()?;
                Some((
                    *id,
                    FrameKey {
                        serial: slot.serial,
                        ..key
                    },
                ))
            })
            .collect();
        for (id, key) in due {
            self.request(id, key);
        }
        changed
    }

    fn title(&self) -> Option<String> {
        let title = self.browser.with_strip(|strip| {
            strip
                .tabs
                .get(strip.active)
                .map(|tab| tab.title.clone())
                .unwrap_or_default()
        });
        Some(format!("{title} — Rustic"))
    }

    fn text_entry(&self) -> Option<(f64, f64, f64, f64)> {
        if let Some((x, y, width, height)) = self.browser.text_entry(self.strip_width) {
            let ui = self.browser.ui_scale();
            return Some((x * ui, y * ui, width * ui, height * ui));
        }
        if self.browser.focus() != Focus::Page {
            return None;
        }
        // A focused page field: its box below the strip, at the tab's zoom.
        let (x, y, width, height) = self.active().filter(|slot| slot.live)?.editing?;
        let zoom = self.browser.tab().zoom;
        let window = |v: f64| (v * zoom).max(0.0);
        Some((
            window(x),
            window(y) + self.chrome_height(),
            window(width).max(1.0),
            window(height).max(16.0),
        ))
    }

    fn describe(&self) -> Option<String> {
        let editing = match self
            .active()
            .map(|slot| (slot.editing.is_some(), slot.composing))
        {
            Some((true, true)) => "composing",
            Some((true, false)) => "field",
            _ => "none",
        };
        let live = self.slots.values().filter(|slot| slot.live).count();
        let cached = self.bfcache.as_ref().map_or(0, BackForwardCache::len);
        Some(format!(
            "{} bfcache={cached} restored={} discarded={} page-edit={editing} live-pages={live}",
            self.browser.describe(),
            self.restored,
            self.discarded
        ))
    }

    fn accessibility(&mut self) -> Option<rustic_a11y::AxTree> {
        if !self.accessible {
            self.accessible = true;
            self.tree_wanted = self.active().is_none_or(|slot| slot.tree.is_none());
        }
        let tab = self.browser.tab();
        let failed = matches!(tab.load, Load::Failed(_));
        if failed || tab.entry().target == Target::Blank || tab.entry().target.is_browser_page() {
            return None;
        }
        self.active().and_then(|slot| slot.tree.clone())
    }

    fn accessibility_action(
        &mut self,
        node: rustic_a11y::AxId,
        action: rustic_a11y::ActionRequest,
    ) -> bool {
        let request = match action {
            rustic_a11y::ActionRequest::Focus => AssistiveRequest::Focus,
            rustic_a11y::ActionRequest::Click => AssistiveRequest::Click,
            rustic_a11y::ActionRequest::SetValue(text) => AssistiveRequest::SetValue(text),
            rustic_a11y::ActionRequest::SetSelection(anchor, focus) => {
                AssistiveRequest::SetSelection { anchor, focus }
            }
            // The page scrolls itself into view on focus; a bare request
            // has no page input yet.
            rustic_a11y::ActionRequest::ScrollIntoView => return false,
        };
        let live = self.live();
        self.send_to_page(Job::Assist {
            node: node.0,
            request,
        });
        live
    }
}

/// `view`: the browser window (UI-01, UI-02).
/// The memory pressure level `RUSTIC_TEST_MEMORY_PRESSURE` fixes
/// (`moderate` or `critical`), for tests of tab discarding (ADR 0119).
fn forced_pressure() -> Option<rustic_base::MemoryPressure> {
    match std::env::var("RUSTIC_TEST_MEMORY_PRESSURE").ok()?.as_str() {
        "moderate" => Some(rustic_base::MemoryPressure::Moderate),
        "critical" => Some(rustic_base::MemoryPressure::Critical),
        _ => None,
    }
}

pub fn view_command(args: &[OsString]) -> u8 {
    let usage = |message: &str| {
        eprintln!("rustic view: {message}\n\n{}", crate::USAGE);
        2
    };
    if broker::single_process() {
        return usage(
            "view shows pages from renderer processes; it cannot run with --single-process",
        );
    }
    // The interactive browser window reaches the public web out of the box
    // (`web.network_default`), preserving public-unicast SSRF isolation and
    // honoring `--offline` or explicit `--allow-origin` overrides.
    crate::network::enable_browser_window_access();
    // Speculation-rules prefetches answer this window's later navigations
    // (ADR 0118).
    crate::network::enable_navigation_prefetch();
    let mut size = (1024, 768);
    let mut exit_after = None;
    let mut bfcache = true;
    let mut rest = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.to_str() {
            Some("--") => {
                rest.push(arg.clone());
                rest.extend(iter.by_ref().cloned());
            }
            Some("--window") => {
                let parsed = iter
                    .next()
                    .and_then(|v| v.to_str())
                    .and_then(|v| v.split_once('x'))
                    .and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)))
                    .filter(|&(w, h)| (64..=8192).contains(&w) && (64..=8192).contains(&h));
                match parsed {
                    Some(parsed) => size = parsed,
                    None => return usage("--window requires WxH with each side from 64 to 8192"),
                }
            }
            Some("--no-bfcache") => bfcache = false,
            Some("--exit-after") => {
                match iter
                    .next()
                    .and_then(|v| v.to_str())
                    .and_then(|v| v.parse::<u32>().ok())
                {
                    Some(frames) if frames > 0 => exit_after = Some(frames),
                    _ => return usage("--exit-after requires a positive frame count"),
                }
            }
            Some(
                "--viewport" | "--scale" | "--zoom" | "--output" | "--frames" | "--find"
                | "--find-index" | "--scroll" | "--report-scroll",
            ) => {
                return usage("the window sets the view; use --window WxH");
            }
            _ => rest.push(arg.clone()),
        }
    }
    let path = rest.pop();
    if rest.last().is_some_and(|arg| arg == "--") {
        rest.pop();
    }
    let script = match std::env::var(SCRIPT_VARIABLE) {
        Ok(text) => match rustic_shell::Script::parse(&text) {
            Ok(script) => Some(script),
            Err(error) => {
                eprintln!("rustic view: {error}");
                return 2;
            }
        },
        Err(_) => None,
    };
    let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let (first, title) = match path {
        None => (Target::Blank, "Rustic".to_owned()),
        Some(path) => {
            let first = if crate::network::is_network_argument(&path) {
                Target::Url(path.to_string_lossy().into_owned())
            } else if path == "about:blank" {
                Target::Blank
            } else if let Some(Ok(page)) = path
                .to_str()
                .filter(|text| text.starts_with("rustic:"))
                .map(|text| Target::from_entry(text, &base))
            {
                // A browser page (rustic://settings and the rest).
                page
            } else {
                Target::File(PathBuf::from(&path))
            };
            let title = format!("{} — Rustic", Path::new(&path).to_string_lossy());
            (first, title)
        }
    };
    let mut browser = Browser::new(first, crate::storage::label(), base);
    let (settings, notice) = crate::storage::load_settings();
    browser.settings = settings;
    browser.download = notice;
    // Site permissions follow the settings' defaults, and grants a site
    // has not used for `permissions.auto_revoke_days` are revoked.
    browser.permissions.store = crate::storage::load_permissions();
    browser.history = crate::storage::load_history();
    browser.bookmarks = crate::storage::load_bookmarks();
    browser.downloads = crate::storage::load_downloads();
    browser.site_zoom = crate::storage::load_zoom();
    browser.private = crate::storage::is_private();
    // Reopen last time's tabs (HAR-09); a page named on the command line
    // opens after them.
    if browser.settings.text("startup.open").as_deref() == Some("restore") {
        if let Some(text) = crate::storage::load_session() {
            let saved = rustic_harness::session::SavedSession::from_text(&text);
            let named = browser.tab().entry().target != Target::Blank;
            browser.restore(saved, named);
        }
    }
    browser.permissions.follow(&browser.settings);
    let days = browser
        .settings
        .integer("permissions.auto_revoke_days")
        .unwrap_or(90);
    let revoked = browser
        .permissions
        .store
        .auto_revoke(chrome::epoch_seconds(), u64::try_from(days).unwrap_or(0));
    if !revoked.is_empty() {
        let _ = crate::storage::save_permissions(&browser.permissions.store);
    }
    let collapsed = browser.collapsed;
    let workspace_index = browser.tab().workspace;
    let page = ViewPage {
        browser,
        options: rest,
        slots: HashMap::new(),
        uses: 0,
        shown: HashMap::new(),
        strip: None,
        page_height: f64::from(size.1),
        scale: 1.0,
        strip_width: f64::from(size.0),
        visible: true,
        accessible: false,
        tree_wanted: false,
        bfcache: bfcache.then(BackForwardCache::default),
        restored: 0,
        pressure: rustic_base::PressureMonitor::default(),
        hover: None,
        forced_pressure: forced_pressure(),
        pressure_level: rustic_base::MemoryPressure::Normal,
        discarded: 0,
        saved_session: String::new(),
        strip_cache: chrome::StripCache::default(),
        notice_up: false,
        sources: HashMap::new(),
        zen_sidebar: crate::zen_shell::LiveSidebarState {
            collapsed,
            workspace_index,
            enabled: script.is_none() || std::env::var_os("RUSTIC_ZEN_SIDEBAR").is_some(),
            ..crate::zen_shell::LiveSidebarState::default()
        },
        sidebar_surface: None,
        first_row: 0,
        dragged: None,
        revealed: None,
        waker: SharedWaker::default(),
        session_flush_at: None,
    };
    let config = rustic_shell::WindowConfig {
        title,
        size,
        exit_after,
        script,
        capture: std::env::var_os(CAPTURE_VARIABLE).map(PathBuf::from),
    };
    crate::broker::enable_spare_renderer();
    let status = match rustic_shell::run(config, page) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("rustic view: {}", EscapedText(&error));
            1
        }
    };
    crate::broker::shutdown_spare_renderer();
    status
}

/// Open a private window: this program again, with a private profile and
/// the empty page. It shares nothing with this window.
fn open_private_window() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let spawned = std::process::Command::new(exe)
        .args(["view", "--private", "about:blank"])
        .stdin(std::process::Stdio::null())
        .spawn();
    if let Err(error) = spawned {
        eprintln!("rustic view: cannot open a private window: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_back_forward_cache_is_keyed_by_tab_and_entry_and_bounded() {
        let mut cache = BackForwardCache::default();
        assert!(cache.insert(1, 0, "tab 1 entry 0").is_empty());
        assert!(cache.insert(2, 0, "tab 2 entry 0").is_empty());
        // Another tab's page for the same entry number is never given out.
        assert_eq!(cache.take(3, 0), None);
        assert_eq!(cache.take(2, 0), Some((false, "tab 2 entry 0")));
        assert_eq!(cache.take(2, 0), None);
        // Caching an entry again replaces its page.
        assert_eq!(cache.insert(1, 0, "again"), ["tab 1 entry 0"]);
        // Beyond the bound the oldest page goes.
        assert!(cache.insert(1, 1, "b").is_empty());
        assert!(cache.insert(1, 2, "c").is_empty());
        assert_eq!(cache.insert(1, 3, "d"), ["again"]);
        assert_eq!(cache.len(), MAX_BFCACHE_PAGES);
        // Entries gone from their history are dropped.
        cache.retain(|_, entry| entry != 2);
        assert_eq!(cache.len(), 2);
        cache.pages[0].2 = true;
        assert_eq!(cache.take(1, 1), Some((true, "b")));
    }

    #[test]
    fn keys_reach_the_page_as_dom_keys() {
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        assert_eq!(
            dom_key(&Key::Character('a'), shift),
            Some(("A".into(), "KeyA".into()))
        );
        assert_eq!(
            dom_key(&Key::Space, Modifiers::default()),
            Some((" ".into(), "Space".into()))
        );
        assert_eq!(
            dom_key(&Key::Left, Modifiers::default()),
            Some(("ArrowLeft".into(), "ArrowLeft".into()))
        );
        assert_eq!(modifier_bits(shift), MODIFIER_SHIFT);
    }

    #[test]
    fn inbox_prioritizes_input_over_frames_without_crossing_barriers() {
        let frame = |serial: u64| Job::Frame {
            key: FrameKey {
                tab: 1,
                generation: 1,
                serial,
                css: (800, 600),
                scale: 1.0,
                zoom: 1.0,
                scroll: (0.0, 0.0),
                find: None,
            },
            ask: FrameAsk {
                width: 800,
                height: 600,
                scale: 1.0,
                zoom: 1.0,
                scroll: None,
                elapsed_us: 0,
                find: None,
            },
            tree: false,
        };
        let (tx, rx) = channel();
        let mut inbox = Inbox {
            jobs: rx,
            held: VecDeque::new(),
        };
        // Input queued behind frames runs first, in original order; stale frames coalesce.
        tx.send(frame(1)).unwrap();
        tx.send(frame(2)).unwrap();
        tx.send(Job::Key {
            key: "a".into(),
            code: "KeyA".into(),
            modifiers: 0,
        })
        .unwrap();
        tx.send(Job::Click {
            x: 10.0,
            y: 20.0,
            modifiers: 0,
        })
        .unwrap();
        assert!(matches!(inbox.next(), Some(Job::Key { key, .. }) if key == "a"));
        assert!(matches!(inbox.next(), Some(Job::Click { .. })));
        assert!(matches!(inbox.next(), Some(Job::Frame { key, .. }) if key.serial == 2));

        // Input behind a lifecycle/navigation barrier is not promoted ahead of a frame.
        tx.send(frame(3)).unwrap();
        tx.send(Job::Close).unwrap();
        tx.send(frame(4)).unwrap();
        tx.send(Job::Key {
            key: "b".into(),
            code: "KeyB".into(),
            modifiers: 0,
        })
        .unwrap();
        assert!(matches!(inbox.next(), Some(Job::Frame { key, .. }) if key.serial == 3));
        assert!(matches!(inbox.next(), Some(Job::Close)));
        assert!(matches!(inbox.next(), Some(Job::Key { key, .. }) if key == "b"));
    }

    #[test]
    fn phase4_waker_driven_scroll_debounce_and_zero_copy_strip_cache() {
        use rustic_shell::Content as _;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let browser = Browser::new(Target::Blank, "test".into(), PathBuf::from("."));
        let mut page = ViewPage::new_headless_for_test(browser, false);
        assert!(page.waker_driven());

        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        page.set_waker(rustic_shell::Waker::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        }));
        wake_shell(&page.waker);
        assert_eq!(wakes.load(Ordering::Relaxed), 1);

        // Scroll persistence is debounced into next_wake() instead of writing on every tick.
        assert!(page.next_wake().is_none());
        page.persist_scroll();
        assert!(page.next_wake().is_some());

        // StripCache::paint_arc returns the exact same Arc on repeated hits (zero pixel copies).
        let mut cache = chrome::StripCache::default();
        let html = "<!doctype html><html><body><div>strip</div></body></html>".to_owned();
        let first = cache.paint_arc(html.clone(), 320, 48, 1.0).unwrap();
        let second = cache.paint_arc(html, 320, 48, 1.0).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
    }
}
