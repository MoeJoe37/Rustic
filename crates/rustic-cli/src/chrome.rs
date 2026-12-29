//! The window's trusted UI (ISO-05, TD-173): the address display, the
//! permission prompt and the clipboard rules, drawn and decided by the
//! broker, outside anything a page paints.
//!
//! The shell shows this strip above the page and never lets page pixels
//! into it (`rustic_shell::present`). The strip is a document this module
//! writes itself, every value escaped and limited to printable ASCII (hosts
//! in their ASCII form, so look-alike Unicode never reaches the address),
//! rendered in this process without scripts. The address is the URL the
//! broker committed (`crate::broker::committed_url`); no renderer reports
//! it.
//!
//! Permissions follow the browser rules a page cannot bend: only secure
//! contexts with a non-opaque origin may ask, only with transient user
//! activation, one prompt at a time, decisions are kept per origin for the
//! session, three dismissals embargo the origin, a prompt dies with its
//! document, and its buttons ignore clicks for [`INPUT_PROTECTION`] after
//! it appears so a page cannot time a click onto it.

use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Instant;

use rustic_harness::i18n::{self, Language, Message};
use rustic_harness::icons::Icon;
use rustic_harness::tokens::{self, Rgb, Role, Theme, metrics};

use rustic_engine::Engine;
use rustic_net::csp::CspList;
use rustic_style::FetchError;
use rustic_url::{Origin, Url};

use crate::loader::{self, LoaderLimits};
use crate::network::{ResourceKind, Session, SessionDocument};

/// The height of each row under the toolbar (find bar, prompt, notice),
/// in CSS pixels (`tokens::metrics::FIND_ROW`).
pub const ROW: u32 = metrics::FIND_ROW;

/// The strip without extra rows: the tab row, the toolbar and the
/// boundary line under them (HAR-03: 36 + 40 + 1).
pub const BASE: u32 = metrics::TAB_ROW + metrics::TOOLBAR_ROW + metrics::BOUNDARY;

pub use rustic_harness::permissions::{EMBARGO_DISMISSALS, INPUT_PROTECTION};

/// The average width of a character of the strip's 13px UI text, for
/// fitting titles and addresses (TD-298).
const CHARACTER_WIDTH: f64 = 7.0;

/// What the address display says about the connection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Security {
    /// A secure context: `https:`, `wss:` or a loopback `http:` host.
    Secure,
    /// Anything else on the network: shown as "Not secure".
    NotSecure,
    /// A local file.
    File,
    /// No host to show (`about:`, `data:`, ...).
    Opaque,
}

/// The address as the strip shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Address {
    /// The connection state.
    pub security: Security,
    /// The scheme and host (ASCII), the part a user must be able to trust.
    pub host: String,
    /// The rest (port, path, query), shown less prominently.
    pub detail: String,
}

/// Printable ASCII only: anything else becomes `?`.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '?'
            }
        })
        .collect()
}

/// The address display for `url`. Credentials and the fragment are never
/// shown; the host is in its ASCII (punycode) form.
pub fn address(url: &Url) -> Address {
    let scheme = url.scheme();
    let Some(host) = url.host().map(rustic_url::Host::serialize) else {
        let security = if scheme == "file" {
            Security::File
        } else {
            Security::Opaque
        };
        let shown = url.serialize_without_fragment();
        let (host, detail) = if scheme == "file" {
            ("file://".to_owned(), url.pathname())
        } else {
            (shown, String::new())
        };
        return Address {
            security,
            host: printable(&host),
            detail: printable(&detail),
        };
    };
    let security = if scheme == "file" {
        Security::File
    } else if rustic_net::mixed_content::is_secure_context(&url.origin(), None) {
        Security::Secure
    } else {
        Security::NotSecure
    };
    let mut detail = String::new();
    if let Some(port) = url.port() {
        let _ = write!(detail, ":{port}");
    }
    detail.push_str(&url.pathname());
    if let Some(query) = url.query() {
        let _ = write!(detail, "?{query}");
    }
    Address {
        security,
        host: printable(&format!("{scheme}://{host}")),
        detail: printable(&detail),
    }
}

/// Fit `address` into `characters`: the host keeps its end (the
/// registrable domain) and loses its start; the detail loses its end.
pub fn elide(address: &Address, characters: usize) -> (String, String) {
    let host_len = address.host.chars().count();
    if host_len > characters {
        let keep = characters.saturating_sub(3);
        let tail: String = address.host.chars().skip(host_len - keep).collect();
        return (format!("...{tail}"), String::new());
    }
    let room = characters - host_len;
    let detail_len = address.detail.chars().count();
    if detail_len <= room {
        return (address.host.clone(), address.detail.clone());
    }
    let keep = room.saturating_sub(3);
    let head: String = address.detail.chars().take(keep).collect();
    let detail = if room >= 3 {
        format!("{head}...")
    } else {
        String::new()
    };
    (address.host.clone(), detail)
}

pub use rustic_harness::permissions::{Answer, Decision, Pending, Permission};
use rustic_harness::permissions::{Request, Rule};

/// The wall clock in seconds since the Unix epoch (0 before it).
pub fn epoch_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The window's permission decisions (HAR-05): the harness store, the
/// rules the settings give each permission, and the broker's own checks
/// (only secure, non-opaque origins may ask).
#[derive(Clone, Debug, Default)]
pub struct Permissions {
    /// The decisions, the prompt and the embargo.
    pub store: rustic_harness::permissions::Permissions,
    /// The settings' rule per permission (ask when unset).
    rules: Vec<(Permission, Rule)>,
    /// Decisions changed since the last save.
    pub dirty: bool,
}

impl Permissions {
    /// The prompt on screen.
    pub fn pending(&self) -> Option<&Pending> {
        self.store.pending()
    }

    /// Take each permission's default from `settings`.
    pub fn follow(&mut self, settings: &rustic_harness::settings::Settings) {
        self.rules = Permission::ALL
            .into_iter()
            .filter_map(|p| {
                let word = settings.text(p.setting()?)?;
                Some((p, Rule::from_setting(&word)))
            })
            .collect();
    }

    fn rule(&self, permission: Permission) -> Rule {
        self.rules
            .iter()
            .find(|(p, _)| *p == permission)
            .map_or(Rule::Ask, |&(_, rule)| rule)
    }

    /// A page of `origin` asks for `permission`.
    pub fn request(
        &mut self,
        origin: &Origin,
        permission: Permission,
        activation: bool,
        now: Instant,
    ) -> Decision {
        let eligible =
            !origin.is_opaque() && rustic_net::mixed_content::is_secure_context(origin, None);
        let serialized = origin.serialize();
        let decision = self.store.request(
            Request {
                origin: &serialized,
                permission,
                eligible,
                activation,
                rule: self.rule(permission),
            },
            now,
            epoch_seconds(),
        );
        if decision == Decision::Granted {
            // The last use moved forward.
            self.dirty = true;
        }
        decision
    }

    /// The user answered the prompt; see the harness for input
    /// protection. Returns what was decided.
    pub fn answer(
        &mut self,
        answer: Answer,
        now: Instant,
    ) -> Option<(String, Permission, Decision)> {
        let decided = self.store.answer(answer, now, epoch_seconds());
        if decided.is_some() && answer != Answer::Dismiss {
            self.dirty = true;
        }
        decided
    }

    /// The document changed: a prompt on screen is dismissed.
    pub fn navigated(&mut self, now: Instant) {
        self.store.navigated(now);
    }

    /// Forget a site's decision.
    pub fn reset(&mut self, origin: &str, permission: Permission) -> bool {
        let reset = self.store.reset(origin, permission);
        self.dirty |= reset;
        reset
    }

    /// `navigator.clipboard.write*`: no prompt, but only a secure,
    /// focused document with transient activation.
    pub fn clipboard_write(origin: &Origin, activation: bool, focused: bool) -> bool {
        !origin.is_opaque()
            && rustic_net::mixed_content::is_secure_context(origin, None)
            && activation
            && focused
    }

    /// `navigator.clipboard.read*`: a prompt like any permission, and
    /// only for the focused document.
    pub fn clipboard_read(
        &mut self,
        origin: &Origin,
        activation: bool,
        focused: bool,
        now: Instant,
    ) -> Decision {
        if !focused {
            return Decision::Denied;
        }
        self.request(origin, Permission::ClipboardRead, activation, now)
    }
}

/// The site panel: the active page's origin and its kept decisions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SiteView {
    /// The origin, serialized.
    pub origin: String,
    /// Each decision: the permission and whether it is allowed.
    pub entries: Vec<(Permission, bool)>,
}

/// A rectangle in CSS pixels from the strip's top-left corner: left, top,
/// width, height.
pub type Rect = (f64, f64, f64, f64);

/// What a click in the strip can hit. The drawing and the hit test share
/// [`layout`], so what is drawn is what is clicked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Region {
    /// A tab (switches to it).
    Tab(usize),
    /// A tab's close button.
    CloseTab(usize),
    /// The new-tab button.
    NewTab,
    /// Back.
    Back,
    /// Forward.
    Forward,
    /// Reload, or Stop while loading.
    Reload,
    /// The address field.
    Address,
    /// The zoom level (resets it).
    Zoom,
    /// The find field.
    FindField,
    /// Previous match.
    FindPrevious,
    /// Next match.
    FindNext,
    /// Close the find bar.
    FindClose,
    /// The prompt's Block button.
    Block,
    /// The prompt's Allow button.
    Allow,
    /// Close the download notice.
    DownloadClose,
    /// The site information button at the start of the plate.
    SiteInfo,
    /// Reset the site panel's decision at this index.
    SiteReset(usize),
    /// The history suggestion at this index.
    Suggestion(usize),
    /// The star at the end of the plate (bookmark this page).
    Star,
    /// The bookmarks bar item at this index.
    BarItem(usize),
    /// The toolbar's downloads button.
    Downloads,
    /// "Show all downloads" in the downloads panel.
    AllDownloads,
    /// The toolbar's Shields button.
    Shields,
    /// The Shields panel's switch for this site.
    ShieldsToggle,
    /// "Shields settings" in the Shields panel.
    ShieldsPage,
    /// The toolbar's extensions button.
    Extensions,
    /// The extension action at this index of the extensions panel.
    ExtensionAction(usize),
    /// "Manage extensions" in the extensions panel.
    ExtensionsPage,
}

/// One tab as the strip shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TabView {
    /// Its title (the address, for now: pages cannot set the strip's
    /// text).
    pub title: String,
    /// Whether it is loading.
    pub loading: bool,
    /// Whether it is pinned (narrow, first, no close button).
    pub pinned: bool,
    /// Its group's colour slot, if it is in a group.
    pub group: Option<usize>,
}

/// The address field as the strip shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AddressView {
    /// The committed address (not being edited).
    Committed(Address),
    /// The user's own text being edited, with the caret's character
    /// index and any IME composition at the caret.
    Editing {
        /// The text.
        text: String,
        /// The caret, in characters.
        caret: usize,
        /// Whether the whole text is selected (typing replaces it).
        selected: bool,
        /// The IME composition, shown at the caret.
        preedit: String,
        /// The inline completion after the text (selected; typing
        /// replaces it), empty for none.
        inline: String,
    },
}

/// The find bar as the strip shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FindView {
    /// The query.
    pub text: String,
    /// The caret, in characters.
    pub caret: usize,
    /// The IME composition at the caret.
    pub preedit: String,
    /// Match count and the active match, once the page reported them.
    pub result: Option<(usize, usize)>,
}

/// Everything the strip shows.
#[derive(Clone, Debug)]
pub struct Strip<'a> {
    /// The tabs, left to right.
    pub tabs: &'a [TabView],
    /// The active tab.
    pub active: usize,
    /// Whether back and forward lead anywhere.
    pub back: bool,
    /// See `back`.
    pub forward: bool,
    /// Whether the active tab is loading (Reload becomes Stop).
    pub loading: bool,
    /// The address field.
    pub address: AddressView,
    /// The active tab's zoom factor.
    pub zoom: f64,
    /// The find bar, when open.
    pub find: Option<FindView>,
    /// The permission prompt on screen.
    pub prompt: Option<&'a Pending>,
    /// A download notice.
    pub download: Option<String>,
    /// The profile's label.
    pub profile: &'a str,
    /// Whether the interface runs right to left: the strip mirrors (the
    /// address itself stays left to right).
    pub rtl: bool,
    /// The colours to draw with.
    pub theme: Theme,
    /// The site panel, when open.
    pub site: Option<SiteView>,
    /// History suggestions under the address field while it is edited:
    /// each title and URL.
    pub suggestions: Vec<(String, String)>,
    /// The highlighted suggestion.
    pub selected: Option<usize>,
    /// Whether the page is bookmarked (the star is filled).
    pub bookmarked: bool,
    /// The bookmarks bar's titles, when the bar is shown.
    pub bar: Option<Vec<String>>,
    /// The downloads panel, when open: each file's name, what to say
    /// about it, and whether that is a warning.
    pub downloads: Option<Vec<(String, String, bool)>>,
    /// Whether this is a private window (its strip is darker and says so).
    pub private: bool,
    /// The Shields badge: requests blocked on this page's site, when
    /// content filtering is on.
    pub shields_count: Option<u64>,
    /// The Shields panel, when open.
    pub shields: Option<ShieldsView>,
    /// Whether any extension shows a toolbar action.
    pub has_extensions: bool,
    /// The extensions panel, when open: each action's name and badge.
    pub extensions: Option<Vec<(String, Option<String>)>>,
    /// In full screen: the origin shown in the exit notice, while the
    /// notice is up. A full-screen strip has nothing else.
    pub fullscreen: Option<String>,
    /// The interface language of the browser's own words (HAR-12).
    pub language: Language,
}

/// The strip's height in CSS pixels for these rows.
pub fn strip_height(strip: &Strip<'_>) -> u32 {
    if strip.fullscreen.is_some() {
        return ROW;
    }
    let rows = u32::try_from(strip.suggestions.len()).unwrap_or(u32::MAX)
        + u32::from(strip.bar.is_some())
        + strip.downloads.as_ref().map_or(0, |rows| {
            u32::try_from(rows.len().clamp(1, 4) + 1).unwrap_or(u32::MAX)
        })
        + strip.shields.as_ref().map_or(0, |_| 3)
        + strip.extensions.as_ref().map_or(0, |rows| {
            u32::try_from(rows.len().min(6) + 1).unwrap_or(u32::MAX)
        })
        + u32::from(strip.find.is_some())
        + u32::from(strip.prompt.is_some())
        + site_rows(strip)
        + u32::from(strip.download.is_some());
    BASE + ROW * rows
}

/// The rows the site panel takes: one per decision, at least one.
fn site_rows(strip: &Strip<'_>) -> u32 {
    strip.site.as_ref().map_or(0, |site| {
        u32::try_from(site.entries.len().max(1)).unwrap_or(u32::MAX)
    })
}

/// The left edge and width of the address field (the origin plate) in a
/// left-to-right strip `width` CSS pixels wide; prompts hang from it.
fn plate_span(strip: &Strip<'_>, width: f64) -> (f64, f64) {
    let (shields, extensions) = toolbar_extras(strip, width);
    plate_with(width, shields, extensions)
}

/// The plate's span with these optional toolbar buttons after it.
fn plate_with(width: f64, shields: bool, extensions: bool) -> (f64, f64) {
    let button = f64::from(metrics::BUTTON);
    let gap = f64::from(metrics::GRID);
    let left = EDGE + 3.0 * (button + gap) + gap;
    // After the plate: zoom, Shields, extensions, downloads.
    let buttons = 1.0 + f64::from(u8::from(shields)) + f64::from(u8::from(extensions));
    (
        left,
        (width - left - ZOOM_WIDTH - gap - buttons * (button + gap) - EDGE).max(0.0),
    )
}

/// The narrowest the plate gets before toolbar extras give way.
const MIN_PLATE: f64 = 160.0;

/// Which optional toolbar buttons fit: extensions go first, then
/// Shields, so a narrow window keeps a usable address field.
fn toolbar_extras(strip: &Strip<'_>, width: f64) -> (bool, bool) {
    let extensions = strip.has_extensions;
    if plate_with(width, true, extensions).1 >= MIN_PLATE {
        (true, extensions)
    } else if plate_with(width, true, false).1 >= MIN_PLATE {
        (true, false)
    } else {
        (false, false)
    }
}

/// The Shields panel: the page's host, what was blocked on it, and
/// whether Shields are up there.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShieldsView {
    /// The host the panel is about ("" without a web page).
    pub host: String,
    /// Requests blocked on pages of this host.
    pub blocked: u64,
    /// Whether filtering runs on this site.
    pub up: bool,
    /// Whether content filtering is configured at all.
    pub available: bool,
}

/// The rows a panel hanging from a toolbar button takes, and its width.
const PANEL: f64 = 340.0;

/// The strip's outer margin.
const EDGE: f64 = 8.0;
/// The zoom indicator's width.
const ZOOM_WIDTH: f64 = 56.0;
/// Buttons in the rows under the toolbar, and the new-tab button.
const SMALL_BUTTON: f64 = 28.0;

/// Where everything clickable is, left to right.
fn layout_ltr(strip: &Strip<'_>, width: f64) -> Vec<(Region, Rect)> {
    let mut regions = Vec::new();
    let tab_row = f64::from(metrics::TAB_ROW);
    let toolbar = f64::from(metrics::TOOLBAR_ROW);
    let button = f64::from(metrics::BUTTON);
    let target = f64::from(metrics::MIN_TARGET);
    let gap = f64::from(metrics::GRID);
    let row = f64::from(ROW);
    // The tab row: tabs sit on the toolbar, the new-tab button after
    // them, the profile label at the end.
    let profile = (strip.profile.chars().count().min(24) as f64 + 2.0) * CHARACTER_WIDTH;
    let room = (width - 2.0 * EDGE - profile - SMALL_BUTTON - gap).max(0.0);
    let pinned_width = f64::from(metrics::TAB_PINNED_WIDTH);
    let pinned = strip.tabs.iter().filter(|t| t.pinned).count();
    let count = (strip.tabs.len() - pinned).max(1) as f64;
    let tab = ((room - pinned_width * pinned as f64) / count)
        .min(f64::from(metrics::TAB_MAX_WIDTH))
        .max(pinned_width);
    let tab_top = 6.0;
    let mut x = EDGE;
    for (index, view) in strip.tabs.iter().enumerate() {
        let w = if view.pinned { pinned_width } else { tab };
        regions.push((Region::Tab(index), (x, tab_top, w - 2.0, tab_row - tab_top)));
        if !view.pinned {
            let close_top = tab_top + (tab_row - tab_top - target) / 2.0;
            regions.push((
                Region::CloseTab(index),
                (x + w - 2.0 - target - gap, close_top, target, target),
            ));
        }
        x += w;
    }
    regions.push((
        Region::NewTab,
        (
            x + gap,
            (tab_row - SMALL_BUTTON) / 2.0 + 2.0,
            SMALL_BUTTON,
            SMALL_BUTTON,
        ),
    ));
    // The toolbar: back, forward, reload/stop, the origin plate, zoom.
    let top = tab_row + (toolbar - button) / 2.0;
    regions.push((Region::Back, (EDGE, top, button, button)));
    regions.push((Region::Forward, (EDGE + button + gap, top, button, button)));
    regions.push((
        Region::Reload,
        (EDGE + 2.0 * (button + gap), top, button, button),
    ));
    let (plate_left, plate_width) = plate_span(strip, width);
    let address_height = f64::from(metrics::ADDRESS_HEIGHT);
    let address_top = tab_row + (toolbar - address_height) / 2.0;
    // The site information button sits inside the plate's start; the
    // rest of the plate edits the address.
    let site_button = target + gap;
    regions.push((
        Region::SiteInfo,
        (
            plate_left + gap,
            address_top + (address_height - target) / 2.0,
            target,
            target,
        ),
    ));
    regions.push((
        Region::Star,
        (
            (plate_left + plate_width - target - gap).max(0.0),
            address_top + (address_height - target) / 2.0,
            target,
            target,
        ),
    ));
    regions.push((
        Region::Address,
        (
            plate_left + site_button,
            address_top,
            (plate_width - 2.0 * site_button).max(0.0),
            address_height,
        ),
    ));
    regions.push((
        Region::Zoom,
        (plate_left + plate_width + gap, top, ZOOM_WIDTH, button),
    ));
    let (shields_button, extensions_button) = toolbar_extras(strip, width);
    let mut after = plate_left + plate_width + gap + ZOOM_WIDTH + gap;
    if shields_button {
        regions.push((Region::Shields, (after, top, button, button)));
        after += button + gap;
    }
    if extensions_button {
        regions.push((Region::Extensions, (after, top, button, button)));
        after += button + gap;
    }
    regions.push((Region::Downloads, (after, top, button, button)));
    let mut next = f64::from(BASE);
    let inner_top = |next: f64| next + (row - SMALL_BUTTON) / 2.0;
    let panel = PANEL.min(width - 2.0 * EDGE);
    let panel_left = (width - EDGE - panel).max(0.0);
    // The Shields panel: the host and count, the switch, the page link.
    if strip.shields.is_some() {
        next += row;
        regions.push((
            Region::ShieldsToggle,
            (
                panel_left + panel - 52.0 - gap * 2.0,
                next + (row - 24.0) / 2.0,
                48.0,
                24.0,
            ),
        ));
        next += row;
        regions.push((Region::ShieldsPage, (panel_left, next, panel, row)));
        next += row;
    }
    if let Some(rows) = &strip.extensions {
        for index in 0..rows.len().min(6) {
            regions.push((
                Region::ExtensionAction(index),
                (panel_left, next, panel, row),
            ));
            next += row;
        }
        regions.push((Region::ExtensionsPage, (panel_left, next, panel, row)));
        next += row;
    }
    // The bookmarks bar, right under the toolbar.
    if let Some(bar) = &strip.bar {
        let mut x = EDGE;
        for (index, title) in bar.iter().enumerate() {
            let chip = (title.chars().count().min(24) as f64 * CHARACTER_WIDTH + 24.0).min(200.0);
            if x + chip > width - EDGE {
                break;
            }
            regions.push((
                Region::BarItem(index),
                (x, inner_top(next), chip, SMALL_BUTTON),
            ));
            x += chip + gap;
        }
        next += row;
    }
    // The downloads panel hangs from its button at the end of the toolbar.
    if let Some(rows) = &strip.downloads {
        next += row * rows.len().clamp(1, 4) as f64;
        let panel = 360.0_f64.min(width - 2.0 * EDGE);
        regions.push((
            Region::AllDownloads,
            ((width - EDGE - panel).max(0.0), next, panel, row),
        ));
        next += row;
    }
    // Suggestions hang from the plate while the address is edited.
    for index in 0..strip.suggestions.len() {
        regions.push((
            Region::Suggestion(index),
            (plate_left, next, plate_width, row),
        ));
        next += row;
    }
    if strip.find.is_some() {
        let top = inner_top(next);
        let field = (width * 0.4).clamp(120.0, 320.0);
        regions.push((Region::FindField, (EDGE, top, field, SMALL_BUTTON)));
        let after = EDGE + field + gap + 96.0;
        regions.push((
            Region::FindPrevious,
            (after, top, SMALL_BUTTON, SMALL_BUTTON),
        ));
        regions.push((
            Region::FindNext,
            (after + SMALL_BUTTON + gap, top, SMALL_BUTTON, SMALL_BUTTON),
        ));
        regions.push((
            Region::FindClose,
            (
                (width - SMALL_BUTTON - EDGE).max(0.0),
                top,
                SMALL_BUTTON,
                SMALL_BUTTON,
            ),
        ));
        next += row;
    }
    if strip.prompt.is_some() {
        // The prompt hangs from the origin plate: its buttons sit at the
        // plate's end, so the origin that asks is always the one above.
        let top = inner_top(next);
        let wide = 72.0;
        let allow_left = (plate_left + plate_width - wide - gap).max(0.0);
        let block_left = (allow_left - wide - 2.0 * gap).max(0.0);
        regions.push((Region::Block, (block_left, top, wide, SMALL_BUTTON)));
        regions.push((Region::Allow, (allow_left, top, wide, SMALL_BUTTON)));
        next += row;
    }
    if let Some(site) = &strip.site {
        let wide = 72.0;
        for index in 0..site.entries.len() {
            regions.push((
                Region::SiteReset(index),
                (
                    (plate_left + plate_width - wide - gap).max(0.0),
                    inner_top(next),
                    wide,
                    SMALL_BUTTON,
                ),
            ));
            next += row;
        }
        if site.entries.is_empty() {
            next += row;
        }
    }
    if strip.download.is_some() {
        regions.push((
            Region::DownloadClose,
            (
                (width - SMALL_BUTTON - EDGE).max(0.0),
                inner_top(next),
                SMALL_BUTTON,
                SMALL_BUTTON,
            ),
        ));
    }
    regions
}

/// Where everything clickable is, for a strip `width` CSS pixels wide;
/// a right-to-left strip is the left-to-right one mirrored.
pub fn layout(strip: &Strip<'_>, width: f64) -> Vec<(Region, Rect)> {
    if strip.fullscreen.is_some() {
        return Vec::new();
    }
    let mut regions = layout_ltr(strip, width);
    if strip.rtl {
        for (_, rect) in &mut regions {
            rect.0 = (width - rect.0 - rect.2).max(0.0);
        }
    }
    regions
}

fn inside((left, top, width, height): Rect, x: f64, y: f64) -> bool {
    x >= left && x < left + width && y >= top && y < top + height
}

/// What a click at (`x`, `y`) CSS pixels hits. Tab close buttons win over
/// their tab.
pub fn hit(strip: &Strip<'_>, width: f64, x: f64, y: f64) -> Option<Region> {
    let regions = layout(strip, width);
    regions
        .iter()
        .find(|(region, rect)| matches!(region, Region::CloseTab(_)) && inside(*rect, x, y))
        .or_else(|| regions.iter().find(|(_, rect)| inside(*rect, x, y)))
        .map(|&(region, _)| region)
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in printable(text).chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

/// At most `room` characters of `text`, with "..." when cut.
fn fit(text: &str, room: usize) -> String {
    let count = text.chars().count();
    if count <= room {
        return text.to_owned();
    }
    let keep = room.saturating_sub(3);
    let head: String = text.chars().take(keep).collect();
    if room >= 3 {
        format!("{head}...")
    } else {
        head
    }
}

/// The colours the strip is drawn with: the harness theme (HAR-03,
/// "verdigris on mineral", `docs/HARNESS.md` section 4) that
/// `RUSTIC_THEME` names (`light`, `dark`, `high-contrast` or `system`,
/// the default, which is light until the OS appearance is wired).
pub fn theme() -> Theme {
    static THEME: OnceLock<Theme> = OnceLock::new();
    *THEME.get_or_init(|| {
        let setting = std::env::var("RUSTIC_THEME").unwrap_or_default();
        Theme::get(tokens::resolve(setting.trim(), false, false))
    })
}

/// Whether the interface runs right to left (`RUSTIC_UI_DIRECTION=rtl`,
/// until interface languages arrive with HAR-12).
pub fn interface_rtl() -> bool {
    static RTL: OnceLock<bool> = OnceLock::new();
    *RTL.get_or_init(|| {
        std::env::var("RUSTIC_UI_DIRECTION").is_ok_and(|v| v.trim().eq_ignore_ascii_case("rtl"))
    })
}

/// The UI scale the strip is drawn at on top of the display scale
/// (`RUSTIC_UI_SCALE`, 0.75 to 2; 1 by default).
pub fn ui_scale() -> f64 {
    static SCALE: OnceLock<f64> = OnceLock::new();
    *SCALE.get_or_init(|| {
        std::env::var("RUSTIC_UI_SCALE")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .map_or(1.0, |v| v.clamp(0.75, 2.0))
    })
}

/// The bundled Public Suffix List, for the origin plate's registrable
/// domain.
fn suffixes() -> &'static rustic_net::site::PublicSuffixList {
    static LIST: OnceLock<rustic_net::site::PublicSuffixList> = OnceLock::new();
    LIST.get_or_init(rustic_net::site::PublicSuffixList::bundled)
}

/// The origin plate's two parts for a host as fitted into the field
/// (`shown`, possibly elided at its start) of the full host `full`: what
/// comes before the registrable domain, and the registrable domain
/// itself. A secure scheme says nothing, so `https://` is not shown.
fn plate(shown: &str, full: &str, security: Security) -> (String, String) {
    let strip_scheme = |host: &str| -> String {
        match security {
            Security::Secure => host.strip_prefix("https://").unwrap_or(host).to_owned(),
            Security::NotSecure => host.strip_prefix("http://").unwrap_or(host).to_owned(),
            Security::File | Security::Opaque => host.to_owned(),
        }
    };
    let shown = strip_scheme(shown);
    if matches!(security, Security::File | Security::Opaque) {
        return (String::new(), shown);
    }
    let full = strip_scheme(full);
    let bare = full.rsplit("://").next().unwrap_or(&full);
    // IP addresses have no registrable domain.
    if bare.starts_with('[') || bare.parse::<std::net::Ipv4Addr>().is_ok() {
        return (String::new(), shown);
    }
    match suffixes().registrable_domain(bare) {
        Some(domain) if shown.ends_with(domain) => {
            let cut = shown.len() - domain.len();
            (shown[..cut].to_owned(), domain.to_owned())
        }
        _ => (String::new(), shown),
    }
}

/// An edited line with its caret: the visible window keeps the caret in
/// view; the caret is a 2px focus-coloured bar before the text after it.
fn edited(text: &str, caret: usize, preedit: &str, room: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let caret = caret.min(chars.len());
    let preedit: String = preedit.chars().collect();
    let room = room.max(4);
    let start = caret.saturating_sub(room.saturating_sub(4));
    let before: String = chars[start..caret].iter().collect();
    let after: String = chars[caret..].iter().take(room).collect();
    let ink = theme().color(Role::Ink);
    let focus = theme().color(Role::Focus);
    let composing = if preedit.is_empty() {
        String::new()
    } else {
        format!(
            "<u style=\"text-decoration:underline;color:{ink}\">{}</u>",
            escape(&preedit)
        )
    };
    format!(
        "<b>{}</b>{composing}<b style=\"border-left:2px solid {focus}\">{}&#8203;</b>",
        escape(&before),
        escape(&after)
    )
}

/// The browser's own words (a message table entry): Unicode kept, markup
/// and bidirectional controls removed. Never used for page or address
/// text, which [`escape`] limits to printable ASCII.
fn own(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// An absolutely placed box with escaped text.
fn boxed(rect: Rect, label: &str, extra: &str) -> String {
    let (left, top, w, h) = rect;
    format!(
        "<span style=\"left:{left}px;top:{top}px;width:{w}px;height:{h}px;line-height:{h}px;{extra}\">{}</span>",
        escape(label)
    )
}

/// An icon the strip places: drawn inline as SVG, or (for the window's
/// cached strip) blended from a pre-drawn bitmap after the strip is
/// rasterized, which keeps 45 elements out of every restyle (TD-306).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlacedIcon {
    /// Which icon.
    pub icon: Icon,
    /// Its colour.
    pub color: Rgb,
    /// Mirrored for right to left.
    pub rtl: bool,
    /// The icon's 16 px square, left and top in strip CSS pixels.
    pub at: (f64, f64),
}

/// Where the strip's icons go.
struct Icons {
    inline: bool,
    placed: Vec<PlacedIcon>,
}

/// An icon button: the icon centred in `rect`, its label as the tooltip.
fn icon_button(
    out: &mut Icons,
    rect: Rect,
    icon: Icon,
    color: Rgb,
    rtl: bool,
    extra: &str,
) -> String {
    let (left, top, w, h) = rect;
    let size = 16.0;
    let (dx, dy) = (((w - size) / 2.0).floor(), ((h - size) / 2.0).floor());
    let glyph = if out.inline {
        format!(
            "<b style=\"position:absolute;left:{dx}px;top:{dy}px;width:16px;height:16px;line-height:0\">{}</b>",
            icon.svg(16, &color.to_string(), rtl)
        )
    } else {
        out.placed.push(PlacedIcon {
            icon,
            color,
            rtl,
            at: (left + dx, top + dy),
        });
        String::new()
    };
    format!(
        "<span title=\"{}\" style=\"left:{left}px;top:{top}px;width:{w}px;height:{h}px;{extra}\">{glyph}</span>",
        escape(icon.label()),
    )
}

/// The strip as an HTML document `width` CSS pixels wide, in its theme.
pub fn document(strip: &Strip<'_>, width: u32) -> String {
    document_in(strip, width, &strip.theme)
}

/// The strip as an HTML document `width` CSS pixels wide in `theme`
/// (HAR-03: geometry from `tokens::metrics`, colours from the theme's
/// roles, icons from `rustic_harness::icons`).
pub fn document_in(strip: &Strip<'_>, width: u32, t: &Theme) -> String {
    document_with(strip, width, t, true).0
}

/// The strip without its icons, and where they go: the window's cached
/// strip blends pre-drawn icons over the raster.
pub fn document_parts(strip: &Strip<'_>, width: u32) -> (String, Vec<PlacedIcon>) {
    document_with(strip, width, &strip.theme, false)
}

fn document_with(
    strip: &Strip<'_>,
    width: u32,
    t: &Theme,
    inline: bool,
) -> (String, Vec<PlacedIcon>) {
    let mut icons = Icons {
        inline,
        placed: Vec::new(),
    };
    // A private window's strip is always drawn in the dark theme, so
    // private browsing is visible at a glance and every colour pair keeps
    // its checked contrast (HARNESS.md section 4).
    let dark = Theme::get(tokens::ThemeName::Dark);
    let t = if strip.private && t.name() == tokens::ThemeName::Light {
        &dark
    } else {
        t
    };
    let surface = t.color(Role::Surface);
    let raised = t.color(Role::Raised);
    let sunken = t.color(Role::Sunken);
    let ink = t.color(Role::Ink);
    let muted = t.color(Role::InkMuted);
    let accent = t.color(Role::Accent);
    let accent_ink = t.color(Role::AccentInk);
    let boundary = t.color(Role::Boundary);
    let focus = t.color(Role::Focus);
    let danger = t.color(Role::Danger);
    let warning = t.color(Role::Warning);
    let radius = metrics::RADIUS_CONTROL;
    let float = metrics::RADIUS_FLOAT;
    let rtl = strip.rtl;
    let (start, end) = if rtl {
        ("right", "left")
    } else {
        ("left", "right")
    };
    let width_f = f64::from(width);
    let regions = layout(strip, width_f);
    let at = |wanted: Region| {
        regions
            .iter()
            .find(|(region, _)| *region == wanted)
            .map(|&(_, rect)| rect)
    };
    let height = strip_height(strip);
    if let Some(origin) = &strip.fullscreen {
        // Full screen: only the exit notice, naming the page's origin.
        let html = format!(
            "<!doctype html><html><head><meta charset=utf-8><style>\
             html,body{{margin:0;background:{surface};color:{ink};\
             font:13px/{height}px system-ui,sans-serif;text-align:center;}}\
             strong{{font-weight:500}} i{{font-style:normal;color:{muted}}}\
             </style></head><body><strong>{}</strong>  <i>is full screen. Press Esc to exit full screen.</i></body></html>",
            escape(origin)
        );
        return (html, Vec::new());
    }
    let tab_row = metrics::TAB_ROW;
    let toolbar_bottom = metrics::TAB_ROW + metrics::TOOLBAR_ROW;
    let mut html = format!(
        "<!doctype html><html dir=\"{}\"><head><meta charset=utf-8><style>\
         html,body{{margin:0;background:{surface};color:{ink};}}\
         div{{position:absolute;left:0;width:{width}px;overflow:hidden;white-space:pre;\
         font:13px system-ui,sans-serif;}}\
         b{{font-weight:normal;color:{ink};}} i{{font-style:normal;color:{muted};}}\
         strong{{font-weight:500;color:{ink};}}\
         span{{position:absolute;box-sizing:border-box;font:13px system-ui,sans-serif;\
         text-align:center;border-radius:{radius}px;color:{ink};overflow:hidden;white-space:pre;}}\
         </style></head><body style=\"height:{height}px\">\
         <div style=\"top:{toolbar_bottom}px;height:1px;background:{boundary}\"></div>",
        if rtl { "rtl" } else { "ltr" }
    );
    // The tab row.
    for (index, tab) in strip.tabs.iter().enumerate() {
        let Some(rect) = at(Region::Tab(index)) else {
            continue;
        };
        let (left, top, w, h) = rect;
        let room = ((w - 44.0) / CHARACTER_WIDTH).floor().max(0.0) as usize;
        // A pinned tab shows the first letter of its title, centred.
        let title = if tab.pinned {
            escape(
                &tab.title
                    .chars()
                    .next()
                    .map(|c| c.to_uppercase().to_string())
                    .unwrap_or_default(),
            )
        } else {
            escape(&fit(&tab.title, room))
        };
        let dot = if tab.loading && !tab.pinned {
            format!("<em style=\"font-style:normal;color:{accent}\">&#8226; </em>")
        } else {
            String::new()
        };
        let style = if index == strip.active {
            format!(
                "background:{raised};color:{ink};border-top:2px solid {accent};\
                 border-radius:{radius}px {radius}px 0 0;"
            )
        } else {
            format!("background:{sunken};color:{muted};border-radius:{radius}px {radius}px 0 0;")
        };
        let (align, pad) = if tab.pinned {
            ("center", 0)
        } else {
            (start, 12)
        };
        let group_bar = match tab.group {
            Some(slot) => {
                let role = [Role::Accent, Role::Focus, Role::Warning][slot % 3];
                format!("border-bottom:3px solid {};", t.color(role))
            }
            None => String::new(),
        };
        let _ = write!(
            html,
            "<span title=\"{}\" style=\"left:{left}px;top:{top}px;width:{w}px;height:{h}px;line-height:{}px;\
             text-align:{align};padding-{start}:{pad}px;{style}{group_bar}\">{dot}{title}</span>",
            escape(&tab.title),
            h - 2.0
        );
        if let Some(close) = at(Region::CloseTab(index)) {
            let color = if index == strip.active { ink } else { muted };
            html.push_str(&icon_button(&mut icons, close, Icon::Close, color, rtl, ""));
        }
    }
    if let Some(rect) = at(Region::NewTab) {
        html.push_str(&icon_button(&mut icons, rect, Icon::NewTab, ink, rtl, ""));
    }
    let profile = fit(strip.profile, 24);
    if !profile.is_empty() {
        let _ = write!(
            html,
            "<div style=\"top:0;{start}:auto;{end}:8px;width:{}px;height:{tab_row}px;\
             line-height:{tab_row}px;text-align:{end};\"><i>{}</i></div>",
            (profile.chars().count() as f64 + 2.0) * CHARACTER_WIDTH,
            escape(&profile)
        );
    }
    // The toolbar's buttons.
    let enabled = |on: bool| if on { ink } else { muted };
    if let Some(rect) = at(Region::Back) {
        html.push_str(&icon_button(
            &mut icons,
            rect,
            Icon::Back,
            enabled(strip.back),
            rtl,
            "",
        ));
    }
    if let Some(rect) = at(Region::Forward) {
        html.push_str(&icon_button(
            &mut icons,
            rect,
            Icon::Forward,
            enabled(strip.forward),
            rtl,
            "",
        ));
    }
    if let Some(rect) = at(Region::Reload) {
        let icon = if strip.loading {
            Icon::Stop
        } else {
            Icon::Reload
        };
        html.push_str(&icon_button(&mut icons, rect, icon, ink, rtl, ""));
    }
    // The origin plate: the site button, then the address.
    if let Some(rect) = at(Region::Address) {
        let (_, top, _, h) = rect;
        let (plate_left, w) = plate_span(strip, width_f);
        let left = if rtl {
            width_f - plate_left - w
        } else {
            plate_left
        };
        let room = ((w - 76.0) / CHARACTER_WIDTH).floor().max(0.0) as usize;
        let editing = matches!(strip.address, AddressView::Editing { .. });
        let inner = match &strip.address {
            AddressView::Committed(address) => {
                // No lock for the normal, secure case; "Not secure" in
                // danger red before the plate otherwise.
                let badge = match address.security {
                    Security::NotSecure => i18n::get(strip.language, Message::NotSecure),
                    Security::Secure | Security::File | Security::Opaque => "",
                };
                let badge_chars = if badge.is_empty() {
                    0
                } else {
                    badge.chars().count() + 2
                };
                let (host, detail) = elide(address, room.saturating_sub(badge_chars));
                let (prefix, domain) = plate(&host, &address.host, address.security);
                let mut plate_html = String::new();
                if !badge.is_empty() {
                    let _ = write!(
                        plate_html,
                        "<em dir=\"auto\" style=\"font-style:normal;color:{danger}\">{}</em>  ",
                        own(badge)
                    );
                }
                if !prefix.is_empty() {
                    let _ = write!(plate_html, "<i>{}</i>", escape(&prefix));
                }
                let _ = write!(plate_html, "<strong>{}</strong>", escape(&domain));
                if !detail.is_empty() {
                    let _ = write!(plate_html, "<i>{}</i>", escape(&detail));
                }
                plate_html
            }
            AddressView::Editing {
                text,
                caret,
                selected,
                preedit,
                inline,
            } => {
                if *selected && preedit.is_empty() {
                    format!(
                        "<b style=\"background:{accent};color:{accent_ink}\">{}</b>",
                        escape(&fit(text, room))
                    )
                } else if !inline.is_empty() && preedit.is_empty() {
                    // The completion is selected after what was typed.
                    let typed = fit(text, room);
                    let left = room.saturating_sub(typed.chars().count());
                    format!(
                        "<b>{}</b><b style=\"background:{accent};color:{accent_ink}\">{}</b>",
                        escape(&typed),
                        escape(&fit(inline, left))
                    )
                } else {
                    edited(text, *caret, preedit, room)
                }
            }
        };
        let border = if editing {
            format!("border:2px solid {focus};")
        } else {
            format!("border:1px solid {sunken};")
        };
        // Addresses read left to right in every interface language.
        let _ = write!(
            html,
            "<span dir=\"ltr\" style=\"left:{left}px;top:{top}px;width:{w}px;height:{h}px;\
             line-height:{}px;text-align:left;padding-left:36px;background:{raised};{border}\">{inner}</span>",
            h - 4.0,
        );
        if let Some(button) = at(Region::SiteInfo) {
            let color = if strip.site.is_some() { accent } else { muted };
            html.push_str(&icon_button(
                &mut icons,
                button,
                Icon::SiteInfo,
                color,
                rtl,
                "",
            ));
        }
        if let Some(button) = at(Region::Star) {
            let color = if strip.bookmarked { accent } else { muted };
            html.push_str(&icon_button(
                &mut icons,
                button,
                Icon::Bookmark,
                color,
                rtl,
                "",
            ));
        }
    }
    if let Some(rect) = at(Region::Shields) {
        let up = strip.shields_count.is_some();
        let color = if strip.shields.is_some() || up {
            accent
        } else {
            muted
        };
        html.push_str(&icon_button(
            &mut icons,
            rect,
            Icon::Shields,
            color,
            rtl,
            "",
        ));
        // The badge: how much was blocked here, in tabular figures.
        if let Some(count) = strip.shields_count.filter(|&c| c > 0) {
            let shown = if count > 99 {
                "99+".to_owned()
            } else {
                count.to_string()
            };
            let (l, t, w, _) = rect;
            let badge = 6.0 + 6.0 * shown.len() as f64;
            let _ = write!(
                html,
                "<span style=\"left:{}px;top:{}px;width:{badge}px;height:14px;line-height:14px;\
                 font-size:10px;font-variant-numeric:tabular-nums;border-radius:7px;\
                 background:{accent};color:{accent_ink}\">{shown}</span>",
                l + w - badge + 2.0,
                t - 2.0
            );
        }
    }
    if let Some(rect) = at(Region::Extensions) {
        let color = if strip.extensions.is_some() {
            accent
        } else {
            ink
        };
        html.push_str(&icon_button(
            &mut icons,
            rect,
            Icon::Extensions,
            color,
            rtl,
            "",
        ));
    }
    if let Some(rect) = at(Region::Downloads) {
        let color = if strip.downloads.is_some() {
            accent
        } else {
            ink
        };
        html.push_str(&icon_button(
            &mut icons,
            rect,
            Icon::Downloads,
            color,
            rtl,
            "",
        ));
    }
    if let Some(rect) = at(Region::Zoom) {
        // Only a zoom other than 100% is worth the space.
        let percent = (strip.zoom * 100.0).round();
        if (percent - 100.0).abs() >= 0.5 {
            html.push_str(&boxed(
                rect,
                &format!("{percent}%"),
                &format!("color:{muted};"),
            ));
        }
    }
    // While the page loads, the boundary carries an accent progress line
    // instead of a spinner.
    if strip.loading {
        let _ = write!(
            html,
            "<div style=\"top:{}px;height:2px;{start}:0;width:{}px;background:{accent};\"></div>",
            toolbar_bottom - 1,
            (width_f * 0.35).round()
        );
    }
    let row = ROW;
    let mut next = BASE;
    if let Some(bar) = &strip.bar {
        let _ = write!(
            html,
            "<div style=\"top:{next}px;height:{row}px;background:{surface};border-bottom:1px solid {sunken};\"></div>"
        );
        if bar.is_empty() {
            let _ = write!(
                html,
                "<div style=\"top:{next}px;height:{row}px;line-height:{row}px;{start}:{EDGE}px;width:{}px;\"><i>  Bookmarks you add to the bar appear here.</i></div>",
                (width_f - 2.0 * EDGE).max(0.0)
            );
        }
        for (index, title) in bar.iter().enumerate() {
            if let Some(rect) = at(Region::BarItem(index)) {
                html.push_str(&boxed(
                    rect,
                    &fit(title, 24),
                    &format!("text-align:{start};padding-{start}:12px;"),
                ));
            }
        }
        next += row;
    }
    let panel = PANEL.min(width_f - 16.0);
    let panel_left = if rtl {
        8.0
    } else {
        (width_f - 8.0 - panel).max(0.0)
    };
    let panel_row = |html: &mut String, top: u32, inner: &str, last: bool| {
        let corners = if last {
            format!("border-radius:0 0 {float}px {float}px;")
        } else {
            String::new()
        };
        let _ = write!(
            html,
            "<div style=\"top:{top}px;height:{row}px;left:{panel_left}px;width:{panel}px;line-height:{row}px;\
             background:{raised};border-bottom:1px solid {sunken};{corners}\">{inner}</div>"
        );
    };
    if let Some(shields) = &strip.shields {
        let room = ((panel - 40.0) / CHARACTER_WIDTH).floor().max(0.0) as usize;
        let first = if !shields.available {
            "<i>  Content filtering is off: no filter lists are loaded.</i>".to_owned()
        } else if shields.host.is_empty() {
            "<i>  Shields work on web pages.</i>".to_owned()
        } else {
            format!(
                "<b>  {}</b>  <i style=\"font-variant-numeric:tabular-nums\">{}</i>",
                escape(&fit(&shields.host, room.saturating_sub(14))),
                own(&i18n::format(
                    strip.language,
                    Message::Blocked,
                    shields.blocked,
                    0
                ))
            )
        };
        panel_row(&mut html, next, &first, false);
        next += row;
        let state = if shields.up {
            "Shields are up for this site"
        } else {
            "Shields are down for this site"
        };
        panel_row(&mut html, next, &format!("<b>  {state}</b>"), false);
        if let Some((l, t, w, h)) = at(Region::ShieldsToggle) {
            let (track, knob) = if shields.up {
                (accent, w - 20.0)
            } else {
                (sunken, 4.0)
            };
            let _ = write!(
                html,
                "<span style=\"left:{l}px;top:{t}px;width:{w}px;height:{h}px;border-radius:12px;\
                 background:{track};border:1px solid {boundary}\"></span>\
                 <span style=\"left:{}px;top:{}px;width:16px;height:16px;border-radius:8px;\
                 background:{raised};border:1px solid {boundary}\"></span>",
                l + knob,
                t + 4.0
            );
        }
        next += row;
        panel_row(
            &mut html,
            next,
            &format!("<em style=\"font-style:normal;color:{accent}\">  Shields settings</em>"),
            true,
        );
        next += row;
    }
    if let Some(rows) = &strip.extensions {
        let room = ((panel - 40.0) / CHARACTER_WIDTH).floor().max(0.0) as usize;
        for (name, badge) in rows.iter().take(6) {
            let badge = badge
                .as_ref()
                .map(|b| format!("  <i>{}</i>", escape(&fit(b, 6))))
                .unwrap_or_default();
            panel_row(
                &mut html,
                next,
                &format!("<b>  {}</b>{badge}", escape(&fit(name, room))),
                false,
            );
            next += row;
        }
        panel_row(
            &mut html,
            next,
            &format!("<em style=\"font-style:normal;color:{accent}\">  Manage extensions</em>"),
            true,
        );
        next += row;
    }
    if let Some(rows) = &strip.downloads {
        let panel = 360.0_f64.min(width_f - 2.0 * f64::from(metrics::GRID) * 2.0);
        let panel_left = if rtl {
            8.0
        } else {
            (width_f - 8.0 - panel).max(0.0)
        };
        let room = ((panel - 32.0) / CHARACTER_WIDTH).floor().max(0.0) as usize;
        if rows.is_empty() {
            let _ = write!(
                html,
                "<div style=\"top:{next}px;height:{row}px;left:{panel_left}px;width:{panel}px;line-height:{row}px;\
                 background:{raised};border-bottom:1px solid {sunken};\"><i>  No downloads yet.</i></div>"
            );
        }
        for (name, said, warn) in rows.iter().take(4) {
            let color = if *warn { danger } else { muted };
            let _ = write!(
                html,
                "<div style=\"top:{next}px;height:{row}px;left:{panel_left}px;width:{panel}px;\
                 background:{raised};border-bottom:1px solid {sunken};\">\
                 <b style=\"position:absolute;left:12px;top:2px;line-height:18px\">{}</b>\
                 <em style=\"position:absolute;left:12px;top:18px;line-height:16px;font-style:normal;font-size:12px;color:{color}\">{}</em></div>",
                escape(&fit(name, room)),
                escape(&fit(said, room + 6))
            );
            next += row;
        }
        if rows.is_empty() {
            next += row;
        }
        if let Some((l, t, w, h)) = at(Region::AllDownloads) {
            let _ = write!(
                html,
                "<div style=\"top:{t}px;height:{h}px;left:{l}px;width:{w}px;line-height:{h}px;text-align:center;\
                 background:{raised};border-radius:0 0 {float}px {float}px;\"><em style=\"font-style:normal;color:{accent}\">Show all downloads</em></div>"
            );
        }
        next += row;
    }
    if !strip.suggestions.is_empty() {
        let (plate_left, plate_width) = plate_span(strip, width_f);
        let card_left = if rtl {
            (width_f - plate_left - plate_width).max(0.0)
        } else {
            plate_left
        };
        let count = strip.suggestions.len();
        for (index, (title, url)) in strip.suggestions.iter().enumerate() {
            let chosen = strip.selected == Some(index);
            let background = if chosen { sunken } else { raised };
            let corners = if index + 1 == count {
                format!("border-radius:0 0 {float}px {float}px;")
            } else {
                String::new()
            };
            let room = ((plate_width - 48.0) / CHARACTER_WIDTH).floor().max(0.0) as usize;
            let shown_url = url
                .split_once("://")
                .map_or(url.as_str(), |(_, rest)| rest)
                .trim_end_matches('/');
            let title_room = room.min(title.chars().count());
            let title_part = if title.is_empty() {
                String::new()
            } else {
                format!(
                    "<b>{}</b>  ",
                    escape(&fit(title, title_room.min(room / 2).max(8)))
                )
            };
            let url_room = room.saturating_sub(title_part.len().min(room));
            let mark = if chosen {
                format!("border-{start}:4px solid {accent};")
            } else {
                format!("border-{start}:4px solid {raised};")
            };
            let _ = write!(
                html,
                "<div dir=\"ltr\" style=\"top:{next}px;height:{row}px;left:{card_left}px;width:{plate_width}px;\
                 line-height:{row}px;background:{background};{mark}border-bottom:1px solid {sunken};{corners}\">\
                 <b>    </b>{title_part}<i>{}</i></div>",
                escape(&fit(shown_url, url_room.max(12)))
            );
            next += row;
        }
    }
    if let Some(find) = &strip.find {
        let _ = write!(
            html,
            "<div style=\"top:{next}px;height:{row}px;background:{surface};\
             border-bottom:1px solid {boundary};\"></div>"
        );
        if let Some(rect) = at(Region::FindField) {
            let (left, top, w, h) = rect;
            let room = ((w - 24.0) / CHARACTER_WIDTH).floor().max(0.0) as usize;
            let _ = write!(
                html,
                "<span style=\"left:{left}px;top:{top}px;width:{w}px;height:{h}px;line-height:{}px;\
                 text-align:{start};padding-{start}:10px;background:{raised};border:2px solid {focus};\">{}</span>",
                h - 4.0,
                edited(&find.text, find.caret, &find.preedit, room)
            );
            let result = match find.result {
                Some((0, _)) => i18n::get(strip.language, Message::NoMatches).to_owned(),
                Some((count, active)) => i18n::format(
                    strip.language,
                    Message::MatchOf,
                    active as u64 + 1,
                    count as u64,
                ),
                None => String::new(),
            };
            if !result.is_empty() {
                let result_left = if rtl {
                    (left - 96.0).max(0.0)
                } else {
                    left + w + 8.0
                };
                let _ = write!(
                    html,
                    "<div style=\"top:{next}px;height:{row}px;line-height:{row}px;left:{result_left}px;width:88px;\">\
                     <i style=\"font-variant-numeric:tabular-nums\">{}</i></div>",
                    own(&result)
                );
            }
        }
        for (region, icon) in [
            (Region::FindPrevious, Icon::Previous),
            (Region::FindNext, Icon::Next),
            (Region::FindClose, Icon::Close),
        ] {
            if let Some(rect) = at(region) {
                html.push_str(&icon_button(&mut icons, rect, icon, ink, rtl, ""));
            }
        }
        next += row;
    }
    if let Some(pending) = strip.prompt {
        // The prompt hangs from the origin plate: a raised card under it,
        // naming the origin that asked, with a warning bar on its start
        // edge. The page below stays out of reach.
        let (plate_left, plate_width) = plate_span(strip, width_f);
        let card_left = if rtl {
            (width_f - plate_left - plate_width).max(0.0)
        } else {
            plate_left
        };
        let block = at(Region::Block).map_or(0.0, |rect| rect.0);
        let room = if rtl {
            ((plate_width - 180.0) / CHARACTER_WIDTH).floor().max(0.0) as usize
        } else {
            ((block - plate_left - 24.0) / CHARACTER_WIDTH)
                .floor()
                .max(0.0) as usize
        };
        let ask = format!(
            "{} wants to {}",
            pending.origin(),
            pending.permission().label()
        );
        let ask: String = ask.chars().take(room).collect();
        let _ = write!(
            html,
            "<div style=\"top:{next}px;height:{row}px;left:{card_left}px;width:{plate_width}px;\
             line-height:{row}px;background:{raised};border-{start}:4px solid {warning};\
             border-bottom:1px solid {boundary};border-radius:0 0 {float}px {float}px;\"><b>  {}</b></div>",
            escape(&ask)
        );
        for (region, label) in [
            (Region::Block, i18n::get(strip.language, Message::Block)),
            (Region::Allow, i18n::get(strip.language, Message::Allow)),
        ] {
            if let Some(rect) = at(region) {
                let style = if region == Region::Allow {
                    format!("background:{accent};color:{accent_ink};")
                } else {
                    format!("background:{sunken};")
                };
                let (l, t, w, h) = rect;
                let _ = write!(
                    html,
                    "<span style=\"left:{l}px;top:{t}px;width:{w}px;height:{h}px;line-height:{h}px;{style}\">{}</span>",
                    own(label)
                );
            }
        }
        next += row;
    }
    if let Some(site) = &strip.site {
        // The site panel hangs from the plate like a prompt.
        let (plate_left, plate_width) = plate_span(strip, width_f);
        let card_left = if rtl {
            (width_f - plate_left - plate_width).max(0.0)
        } else {
            plate_left
        };
        let lines: Vec<(String, Option<usize>)> = if site.entries.is_empty() {
            let text = if site.origin.is_empty() {
                "This page has no site permissions.".to_owned()
            } else {
                format!("{} has no permissions set.", site.origin)
            };
            vec![(text, None)]
        } else {
            site.entries
                .iter()
                .enumerate()
                .map(|(index, (permission, granted))| {
                    let verdict = if *granted { "Allowed" } else { "Blocked" };
                    (format!("{}: {verdict}", permission.title()), Some(index))
                })
                .collect()
        };
        let count = lines.len();
        for (line, (text, index)) in lines.into_iter().enumerate() {
            let last = line + 1 == count;
            let corners = if last {
                format!("border-radius:0 0 {float}px {float}px;")
            } else {
                String::new()
            };
            let room = ((plate_width - 120.0) / CHARACTER_WIDTH).floor().max(0.0) as usize;
            let _ = write!(
                html,
                "<div style=\"top:{next}px;height:{row}px;left:{card_left}px;width:{plate_width}px;\
                 line-height:{row}px;background:{raised};border-{start}:4px solid {accent};\
                 border-bottom:1px solid {boundary};{corners}\"><b>  {}</b></div>",
                escape(&fit(&text, room))
            );
            if let Some(index) = index {
                if let Some(rect) = at(Region::SiteReset(index)) {
                    html.push_str(&boxed(rect, "Reset", &format!("background:{sunken};")));
                }
            }
            next += row;
        }
    }
    if let Some(download) = &strip.download {
        let room = ((width_f - 56.0) / CHARACTER_WIDTH).floor().max(0.0) as usize;
        let _ = write!(
            html,
            "<div style=\"top:{next}px;height:{row}px;line-height:{row}px;background:{raised};\
             border-bottom:1px solid {boundary};\"><b>  {}</b></div>",
            escape(&fit(download, room))
        );
        if let Some(rect) = at(Region::DownloadClose) {
            html.push_str(&icon_button(&mut icons, rect, Icon::Close, ink, rtl, ""));
        }
    }
    html.push_str("</body></html>");
    (html, icons.placed)
}

/// A trusted page the browser shows in place of a document (a load
/// error, a refused download, an empty tab): a heading and a detail line,
/// escaped printable ASCII, in the harness theme.
pub fn message_document(heading: &str, detail: &str) -> String {
    message_document_in(heading, detail, &theme())
}

/// [`message_document`] in `t`.
pub fn message_document_in(heading: &str, detail: &str, t: &Theme) -> String {
    let surface = t.color(Role::Surface);
    let ink = t.color(Role::Ink);
    let muted = t.color(Role::InkMuted);
    let accent = t.color(Role::Accent);
    format!(
        "<!doctype html><html><head><meta charset=utf-8><style>\
         html,body{{margin:0;background:{surface};color:{ink};}}\
         main{{max-width:36em;margin:96px 48px 0;padding-left:20px;border-left:4px solid {accent};}}\
         h1{{font:500 20px/28px system-ui,sans-serif;margin:0 0 8px;}}\
         p{{font:14px/22px system-ui,sans-serif;margin:0;color:{muted};white-space:pre-wrap;}}\
         </style></head><body><main><h1>{}</h1><p>{}</p></main></body></html>",
        escape(heading),
        escape(detail)
    )
}

/// The strip's document: no subresources, no scripts, no storage.
#[derive(Debug)]
struct StripSession {
    url: Url,
    csp: CspList,
}

impl Session for StripSession {
    fn document_url(&self) -> &Url {
        &self.url
    }
    fn csp(&self) -> &CspList {
        &self.csp
    }
    fn fetch(&self, _: &Url, _: &ResourceKind, _: usize) -> Result<Vec<u8>, FetchError> {
        Err(FetchError::Blocked)
    }
    fn charset_of(&self, _: &Url) -> Option<String> {
        None
    }
    fn script_fetch(
        &self,
        _: rustic_engine::ScriptRequest,
    ) -> Result<rustic_engine::ScriptResponse, rustic_engine::NetworkFailure> {
        Err(rustic_engine::NetworkFailure)
    }
    fn storage_host(&self) -> Result<Option<Rc<dyn rustic_engine::StorageHost>>, String> {
        Ok(None)
    }
    fn finish(&self) -> Result<(), String> {
        Ok(())
    }
}

/// Render a trusted `html` document of `css_height` CSS pixels at `width`
/// device pixels and `scale` device pixels per CSS pixel, in this
/// (trusted) process, scripts off: the strip, or a message page.
pub fn paint_trusted(
    html: String,
    width: u32,
    css_height: u32,
    scale: f64,
) -> Result<rustic_raster::Surface, String> {
    let list = trusted_list(html, width, css_height, scale)?;
    rustic_raster::rasterize(
        &list,
        trusted_scale(scale)?,
        rustic_raster::RasterLimits::default(),
        &rustic_base::CancellationToken::default(),
    )
    .map_err(|error| format!("cannot draw the browser's own UI: {error:?}"))
}

fn trusted_scale(scale: f64) -> Result<rustic_layout::DeviceScale, String> {
    rustic_layout::DeviceScale::new(rustic_shell::usable_scale(scale))
        .map_err(|_| "cannot size the browser's own UI".to_owned())
}

/// The display list of a trusted document `width` device pixels wide
/// (parse, style, layout and paint, no raster).
pub fn trusted_list(
    html: String,
    width: u32,
    css_height: u32,
    scale: f64,
) -> Result<rustic_paint::DisplayList, String> {
    let scale = rustic_shell::usable_scale(scale);
    let css_width = ((f64::from(width) / scale).floor() as u32).max(1);
    let url = Url::parse("about:blank", None).map_err(|_| "no strip URL".to_owned())?;
    let document = SessionDocument {
        session: Rc::new(StripSession {
            url,
            csp: CspList::default(),
        }),
        bytes: std::cell::RefCell::new(html.into_bytes()),
        transport_encoding: None,
    };
    let limits = LoaderLimits::default();
    let mut engine = Engine::new(1);
    let parsed = loader::load_session_document(&mut engine, &document, limits)
        .map_err(|error| format!("cannot draw the browser's own UI: {error}"))?;
    let view = rustic_layout::View::new(
        f64::from(css_width),
        f64::from(css_height.max(1)),
        scale,
        1.0,
    )
    .map_err(|_| "cannot size the browser's own UI".to_owned())?;
    loader::trusted_display_list(&parsed, std::path::Path::new("about:blank"), limits, view)
        .map_err(|error| format!("cannot draw the browser's own UI: {error}"))
}

/// Maximum recent strip states retained for instant zero-reparse hits.
const MAX_STRIP_CACHE_SLOTS: usize = 4;

#[derive(Debug)]
struct CachedStrip {
    html: String,
    width: u32,
    css_height: u32,
    scale_bits: u64,
    list: rustic_paint::DisplayList,
    surface: std::sync::Arc<rustic_raster::Surface>,
}

/// The strip kept between redraws: its display list and surface, so a
/// change repaints only the tiles it damaged in place and repeated states
/// return directly without re-parsing (HAR-13, `speed.strip`).
#[derive(Debug, Default)]
pub struct StripCache {
    slots: Vec<CachedStrip>,
}

impl StripCache {
    /// The strip for `html` at `width` device pixels and `scale`: reuses an
    /// identical cached frame directly, repaints only damaged tiles in place
    /// when size and scale are unchanged, or performs a full raster otherwise.
    pub fn paint(
        &mut self,
        html: String,
        width: u32,
        css_height: u32,
        scale: f64,
    ) -> Result<rustic_raster::Surface, String> {
        Ok((*self.paint_arc(html, width, css_height, scale)?).clone())
    }

    /// Zero-copy variant of [`Self::paint`] returning a shared [`Arc`] handle
    /// so repeated cache hits avoid cloning the strip pixel buffer.
    pub fn paint_arc(
        &mut self,
        html: String,
        width: u32,
        css_height: u32,
        scale: f64,
    ) -> Result<std::sync::Arc<rustic_raster::Surface>, String> {
        let key = scale.to_bits();
        if let Some(pos) = self.slots.iter().position(|entry| {
            entry.width == width
                && entry.css_height == css_height
                && entry.scale_bits == key
                && entry.html == html
        }) {
            let hit = self.slots.remove(pos);
            let surface = std::sync::Arc::clone(&hit.surface);
            self.slots.push(hit);
            return Ok(surface);
        }

        let list = trusted_list(html.clone(), width, css_height, scale)?;
        let device = trusted_scale(scale)?;
        let cancellation = rustic_base::CancellationToken::default();
        let limits = rustic_raster::RasterLimits::default();

        let surface = if let Some(prev) = self.slots.last() {
            if prev.width == width && prev.css_height == css_height && prev.scale_bits == key {
                if let Ok(regions) = rustic_raster::damage(&prev.list, &list, device) {
                    let mut next = (*prev.surface).clone();
                    if rustic_raster::repaint(
                        &mut next,
                        &list,
                        device,
                        &regions,
                        limits,
                        &cancellation,
                    )
                    .is_ok()
                    {
                        next
                    } else {
                        rustic_raster::rasterize(&list, device, limits, &cancellation).map_err(
                            |error| format!("cannot draw the browser's own UI: {error:?}"),
                        )?
                    }
                } else {
                    rustic_raster::rasterize(&list, device, limits, &cancellation)
                        .map_err(|error| format!("cannot draw the browser's own UI: {error:?}"))?
                }
            } else {
                rustic_raster::rasterize(&list, device, limits, &cancellation)
                    .map_err(|error| format!("cannot draw the browser's own UI: {error:?}"))?
            }
        } else {
            rustic_raster::rasterize(&list, device, limits, &cancellation)
                .map_err(|error| format!("cannot draw the browser's own UI: {error:?}"))?
        };

        let surface = std::sync::Arc::new(surface);
        if self.slots.len() >= MAX_STRIP_CACHE_SLOTS {
            self.slots.remove(0);
        }
        let out = std::sync::Arc::clone(&surface);
        self.slots.push(CachedStrip {
            html,
            width,
            css_height,
            scale_bits: key,
            list,
            surface,
        });
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// Extension toolbar actions, popups, and Rustic Block native shell panels
// (TD-241, ADR 0102)
// ---------------------------------------------------------------------------

/// Width of one extension action button in the toolbar strip (CSS pixels).
pub const EXTENSION_BUTTON_WIDTH: f64 = 28.0;
/// Maximum ancestor depth walked by the element picker.
const MAX_PICKER_DEPTH: usize = 32;
/// Maximum siblings inspected when computing `:nth-of-type`.
const MAX_PICKER_SIBLINGS: usize = 512;
/// Maximum logger entries shown in the native logger panel.
const MAX_LOGGER_PANEL_ROWS: usize = 200;

/// Trusted shell state for installed extensions' toolbar buttons and any open
/// extension popup.
#[derive(Clone, Debug, Default)]
pub struct ExtensionToolbar {
    /// Visible and enabled toolbar actions for the active tab.
    pub actions: Vec<rustic_extensions::host::ToolbarActionInfo>,
    /// Currently open extension popup, if any.
    pub active_popup: Option<rustic_extensions::host::PopupView>,
}

impl ExtensionToolbar {
    /// Refresh toolbar actions from the broker extension host for `tab`.
    pub fn refresh(&mut self, tab: u64) {
        self.actions = crate::network::extension_toolbar_actions(tab);
        if self
            .active_popup
            .as_ref()
            .is_some_and(|popup| popup.tab != tab)
        {
            self.active_popup = None;
        }
    }

    /// Layout rectangles `(index, rect)` for each visible toolbar action
    /// starting at `left_x`, `top_y` (CSS pixels).
    pub fn layout(&self, left_x: f64, top_y: f64) -> Vec<(usize, Rect)> {
        let mut out = Vec::new();
        let mut x = left_x;
        for (index, action) in self.actions.iter().enumerate() {
            if !action.visible {
                continue;
            }
            out.push((index, (x, top_y, EXTENSION_BUTTON_WIDTH, 20.0)));
            x += EXTENSION_BUTTON_WIDTH + 4.0;
        }
        out
    }

    /// Which toolbar action index a click at `(x, y)` hits, if any.
    pub fn hit(&self, left_x: f64, top_y: f64, x: f64, y: f64) -> Option<usize> {
        self.layout(left_x, top_y)
            .into_iter()
            .find(|(_, rect)| inside(*rect, x, y))
            .map(|(index, _)| index)
    }

    /// Render the extension toolbar strip as trusted HTML.
    pub fn render_toolbar_html(&self, width: u32) -> String {
        let t = theme();
        let (surface, raised, sunken) = (
            t.color(Role::Surface),
            t.color(Role::Raised),
            t.color(Role::Sunken),
        );
        let (ink, muted) = (t.color(Role::Ink), t.color(Role::InkMuted));
        let radius = metrics::RADIUS_CONTROL;
        let mut html = format!(
            "<!doctype html><html><head><meta charset=utf-8><style>\
             html,body{{margin:0;background:{surface};font:12px/20px system-ui,sans-serif;color:{ink};}}\
             .act{{display:inline-block;padding:0 8px;margin:3px 2px;border:1px solid {sunken};\
             border-radius:{radius}px;background:{raised};}} .dis{{color:{muted};background:{sunken};}}\
             .badge{{padding:0 4px;margin-left:4px;border-radius:{radius}px;color:#fff;font-size:10px;}}\
             </style></head><body style=\"width:{width}px;height:{ROW}px;\">"
        );
        for action in &self.actions {
            if !action.visible {
                continue;
            }
            let class = if action.enabled { "act" } else { "act dis" };
            let _ = write!(
                html,
                "<span class=\"{class}\" title=\"{}\">{}",
                escape(&action.title),
                escape(&fit(&action.name, 12))
            );
            if let Some(badge) = &action.badge_text {
                let [r, g, b, _] = action.badge_color.unwrap_or([0x1f, 0x6f, 0xeb, 0xff]);
                let _ = write!(
                    html,
                    "<b class=\"badge\" style=\"background:rgb({r},{g},{b});\">{}</b>",
                    escape(badge)
                );
            }
            html.push_str("</span>");
        }
        html.push_str("</body></html>");
        html
    }

    /// Render the currently open extension popup frame as trusted HTML
    /// (bounded to the popup's declared CSS size cap).
    pub fn render_popup_frame_html(&self) -> Option<String> {
        let popup = self.active_popup.as_ref()?;
        let w = popup
            .width_px
            .min(rustic_extensions::host::POPUP_MAX_WIDTH_PX);
        let h = popup
            .height_px
            .min(rustic_extensions::host::POPUP_MAX_HEIGHT_PX);
        Some(format!(
            "<!doctype html><html><head><meta charset=utf-8><style>\
             html,body{{margin:0;width:{w}px;height:{h}px;background:#fff;color:#111;\
             font:13px/18px sans-serif;overflow:hidden;}}\
             header{{background:#f0f0f0;border-bottom:1px solid #bbb;padding:4px 8px;\
             font:12px/16px monospace;}}\
             main{{padding:8px;}}\
             </style></head><body><header>{} ({})</header><main>{}</main></body></html>",
            escape(&popup.title),
            escape(&popup.page_path),
            escape(&fit(&popup.html, 4096))
        ))
    }
}

/// Which native Rustic Block panel the trusted shell is displaying.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlockerPanel {
    /// The per-tab popup (power button, blocked counts, switches, firewall).
    Popup,
    /// The full dashboard (filter lists, my filters, my rules, trusted sites).
    Dashboard,
    /// The live request logger.
    Logger,
    /// The interactive element picker.
    Picker,
    /// The temporary element zapper.
    Zapper,
}

/// State of an active element-picker selection produced by layout hit-testing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PickerState {
    /// Host of the inspected page.
    pub host: String,
    /// Hit-tested viewport coordinates in CSS pixels.
    pub point: (i32, i32),
    /// DOM node hit by the display list.
    pub node: rustic_dom::NodeId,
    /// Ancestor chain from the hit element up to `body`.
    pub path: Vec<rustic_block::dashboard::PickedElement>,
    /// Candidate cosmetic filters generated from `path`, most specific first.
    pub candidates: Vec<String>,
    /// Currently selected candidate index.
    pub selected: usize,
}

impl PickerState {
    /// The currently selected candidate filter line, if any.
    pub fn selected_filter(&self) -> Option<&str> {
        self.candidates.get(self.selected).map(String::as_str)
    }

    /// Select another candidate by index (clamped).
    pub fn select(&mut self, index: usize) {
        if !self.candidates.is_empty() {
            self.selected = index.min(self.candidates.len() - 1);
        }
    }
}

/// Walk from `node` up to `body` (bounded by `MAX_PICKER_DEPTH`) and build
/// the [`rustic_block::dashboard::PickedElement`] chain for candidate
/// cosmetic-filter generation.
pub fn element_path_from_dom(
    document: &rustic_dom::Document,
    mut node: rustic_dom::NodeId,
) -> Vec<rustic_block::dashboard::PickedElement> {
    let mut path = Vec::new();
    for _ in 0..MAX_PICKER_DEPTH {
        let Ok(entry) = document.node(node) else {
            break;
        };
        if let rustic_dom::NodeKind::Element(element) = entry.kind() {
            let tag = element.name().local().to_ascii_lowercase();
            let mut id = None;
            let mut classes = Vec::new();
            for attr in element.attributes() {
                let name = attr.name().local();
                if name.eq_ignore_ascii_case("id") {
                    let value = String::from_utf16_lossy(attr.value().as_units());
                    if !value.is_empty() {
                        id = Some(value);
                    }
                } else if name.eq_ignore_ascii_case("class") {
                    classes = String::from_utf16_lossy(attr.value().as_units())
                        .split_whitespace()
                        .map(str::to_owned)
                        .collect();
                }
            }
            let mut nth = 1u32;
            let mut prev = entry.previous_sibling();
            let mut checked = 0usize;
            while let Some(sib_id) = prev {
                if checked >= MAX_PICKER_SIBLINGS {
                    break;
                }
                checked += 1;
                let Ok(sib) = document.node(sib_id) else {
                    break;
                };
                if let rustic_dom::NodeKind::Element(sib_el) = sib.kind() {
                    if sib_el.name().local().eq_ignore_ascii_case(&tag) {
                        nth = nth.saturating_add(1);
                    }
                }
                prev = sib.previous_sibling();
            }
            let stop = tag == "body" || tag == "html";
            path.push(rustic_block::dashboard::PickedElement {
                tag,
                id,
                classes,
                nth_of_type: nth,
            });
            if stop {
                break;
            }
        }
        let Some(parent) = entry.parent() else {
            break;
        };
        node = parent;
    }
    path
}

/// Hit-test `display_list` at viewport coordinates `(x, y)` (CSS pixels),
/// walk the hit node's DOM path in `document`, and produce candidate cosmetic
/// filters for `host`.
pub fn pick_element_at(
    display_list: &rustic_paint::DisplayList,
    document: &rustic_dom::Document,
    host: &str,
    x: f64,
    y: f64,
) -> Option<PickerState> {
    let point = rustic_layout::CssPx::new(x)
        .and_then(|cx| Ok((cx, rustic_layout::CssPx::new(y)?)))
        .map(|(cx, cy)| rustic_layout::CssPoint { x: cx, y: cy })
        .ok()?;
    let hit = display_list.hit_test(point)?;
    let path = element_path_from_dom(document, hit.node);
    if path.is_empty() {
        return None;
    }
    let candidates = rustic_block::dashboard::picker_candidates(host, &path);
    Some(PickerState {
        host: host.to_owned(),
        point: (x.round() as i32, y.round() as i32),
        node: hit.node,
        path,
        candidates,
        selected: 0,
    })
}

/// Persist the picker's selected cosmetic filter into `dashboard` ("My filters")
/// and publish the updated filter set to `engine`.
pub fn apply_picked_filter(
    picker: &PickerState,
    dashboard: &mut rustic_block::dashboard::Dashboard,
    lists: &rustic_block::lists::ListManager,
    engine: &rustic_block::engine::BlockEngine,
) -> Option<String> {
    let filter = picker.selected_filter()?.to_owned();
    if !dashboard.add_user_filter(&filter) {
        return None;
    }
    dashboard.publish(engine, lists);
    Some(filter)
}

/// Element zapper: hit-test `(x, y)` in `display_list`, build a one-shot
/// removal plan for the hit element, and remove it from the live `document`
/// without persisting any filter. Returns the zapped CSS selector on success.
pub fn zap_element_at<C: rustic_base::Clock>(
    display_list: &rustic_paint::DisplayList,
    document: &mut rustic_engine::ScriptedDocument<C>,
    host: &str,
    x: f64,
    y: f64,
) -> Option<String> {
    let picked = {
        let dom = document.live_document()?;
        pick_element_at(display_list, &dom, host, x, y)?
    };
    let filter = picked.selected_filter()?;
    let selector = filter.split_once("##")?.1.to_owned();
    let plan = rustic_block::dashboard::zap_plan(&selector)?;
    let (mut world, _) = rustic_block::content::apply_cosmetics(document, &plan).ok()?;
    let _ = rustic_block::content::reapply(document, &mut world);
    drop(world);
    Some(selector)
}

/// Render the native Rustic Block popup panel as trusted HTML.
pub fn render_blocker_popup(model: &rustic_block::dashboard::PopupModel) -> String {
    let mut html = String::from(
        "<!doctype html><html><head><meta charset=utf-8><style>\
         html,body{margin:0;padding:10px;background:#fff;color:#111;font:13px/18px sans-serif;}\
         h1{font:15px/20px sans-serif;margin:0 0 6px;}\
         ul{margin:6px 0;padding-left:18px;}\
         .off{color:#b42318;} .on{color:#1a7f37;}\
         </style></head><body>",
    );
    let state_class = if model.filtering { "on" } else { "off" };
    let state_label = if model.filtering { "ON" } else { "OFF" };
    let _ = write!(
        html,
        "<h1>Rustic Block: {}</h1>\
         <p class=\"{state_class}\">Protection: {state_label}</p>\
         <p>Blocked on this host: {} (total: {})</p><ul>",
        escape(&model.host),
        model.blocked,
        model.blocked_total,
    );
    for (name, enabled) in &model.switches {
        let _ = write!(
            html,
            "<li>{}: {}</li>",
            escape(name),
            if *enabled { "on" } else { "off" }
        );
    }
    html.push_str("</ul>");
    if !model.firewall.is_empty() {
        html.push_str("<h2>Dynamic rules</h2><ul>");
        for rule in &model.firewall {
            let _ = write!(html, "<li>{}</li>", escape(rule));
        }
        html.push_str("</ul>");
    }
    html.push_str("</body></html>");
    html
}

/// Render the native Rustic Block request logger panel as trusted HTML.
pub fn render_blocker_logger(engine: &rustic_block::engine::BlockEngine) -> String {
    let entries = engine.with_logger(|logger| {
        let mut rows: Vec<_> = logger.entries().cloned().collect();
        rows.reverse();
        rows.truncate(MAX_LOGGER_PANEL_ROWS);
        rows
    });
    let mut html = String::from(
        "<!doctype html><html><head><meta charset=utf-8><style>\
         html,body{margin:0;padding:10px;background:#fff;color:#111;font:12px/18px monospace;}\
         h1{font:14px/20px sans-serif;margin:0 0 8px;}\
         li{white-space:pre;}\
         </style></head><body><h1>Rustic Block Logger</h1><ul>",
    );
    for entry in entries {
        let _ = write!(
            html,
            "<li>{:?} {} {} {}</li>",
            entry.outcome,
            escape(&entry.document_host),
            escape(&entry.url),
            escape(entry.filter.as_deref().unwrap_or("")),
        );
    }
    html.push_str("</ul></body></html>");
    html
}

/// Render the active Rustic Block native shell panel (`Popup`, `Dashboard`,
/// `Logger`, `Picker`, or `Zapper`) as trusted HTML paintable by
/// [`paint_trusted`].
pub fn render_blocker_panel(
    panel: BlockerPanel,
    dashboard: &rustic_block::dashboard::Dashboard,
    lists: &rustic_block::lists::ListManager,
    engine: &rustic_block::engine::BlockEngine,
    page: &Url,
    picker: Option<&PickerState>,
) -> String {
    match panel {
        BlockerPanel::Popup => {
            let model = rustic_block::dashboard::PopupModel::new(
                engine,
                page,
                dashboard.settings.advanced_user,
            );
            render_blocker_popup(&model)
        }
        BlockerPanel::Dashboard => {
            rustic_block::dashboard::render_dashboard(dashboard, lists, engine)
        }
        BlockerPanel::Logger => render_blocker_logger(engine),
        BlockerPanel::Picker => {
            let mut html = String::from(
                "<!doctype html><html><head><meta charset=utf-8><style>\
                 html,body{margin:0;padding:10px;background:#fff;color:#111;font:12px/18px monospace;}\
                 .sel{font-weight:bold;background:#e6f0ff;}\
                 </style></head><body><h1>Element Picker</h1>",
            );
            if let Some(state) = picker {
                let _ = write!(
                    html,
                    "<p>Host: {} at ({}, {})</p><ul>",
                    escape(&state.host),
                    state.point.0,
                    state.point.1
                );
                for (index, candidate) in state.candidates.iter().enumerate() {
                    let cls = if index == state.selected {
                        " class=\"sel\""
                    } else {
                        ""
                    };
                    let _ = write!(html, "<li{cls}>{}</li>", escape(candidate));
                }
                html.push_str("</ul>");
            } else {
                html.push_str("<p>Click an element on the page to inspect.</p>");
            }
            html.push_str("</body></html>");
            html
        }
        BlockerPanel::Zapper => message_document(
            "Element Zapper",
            "Click any element on the page to remove it for this view only.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text, None).unwrap()
    }

    #[test]
    fn addresses_show_ascii_hosts_without_credentials_or_fragments() {
        let shown = address(&url("https://user:pw@bücher.example:8443/a?b=1#secret"));
        assert_eq!(shown.security, Security::Secure);
        assert_eq!(shown.host, "https://xn--bcher-kva.example");
        assert_eq!(shown.detail, ":8443/a?b=1");
        assert_eq!(
            address(&url("http://a.test/")).security,
            Security::NotSecure
        );
        assert_eq!(
            address(&url("http://127.0.0.1/")).security,
            Security::Secure
        );
        assert_eq!(address(&url("file:///tmp/a.html")).security, Security::File);
        let opaque = address(&url("data:text/html,<b>hi</b>"));
        assert_eq!(opaque.security, Security::Opaque);
        assert!(
            opaque
                .host
                .chars()
                .all(|c| c.is_ascii_graphic() || c == ' ')
        );
    }

    #[test]
    fn elision_keeps_the_end_of_the_host_and_the_start_of_the_path() {
        let shown = address(&url(
            "https://login.bank.example.attacker.test/very/long/path",
        ));
        let (host, detail) = elide(&shown, 30);
        assert_eq!(host, "....bank.example.attacker.test");
        assert_eq!(host.len(), 30);
        assert!(host.ends_with("attacker.test"));
        assert_eq!(detail, "");
        let (host, detail) = elide(&address(&url("https://a.test/abcdefghij")), 20);
        assert_eq!(host, "https://a.test");
        assert_eq!(detail, "/ab...");
        let (_, detail) = elide(&address(&url("https://a.test/x")), 40);
        assert_eq!(detail, "/x");
    }

    #[test]
    fn prompts_need_a_secure_origin_activation_and_no_other_prompt() {
        let now = Instant::now();
        let secure = url("https://a.test/").origin();
        let mut permissions = Permissions::default();
        assert_eq!(
            permissions.request(
                &url("http://a.test/").origin(),
                Permission::Camera,
                true,
                now
            ),
            Decision::Denied
        );
        assert_eq!(
            permissions.request(
                &url("data:text/html,x").origin(),
                Permission::Camera,
                true,
                now
            ),
            Decision::Denied
        );
        assert_eq!(
            permissions.request(&secure, Permission::Camera, false, now),
            Decision::Denied
        );
        assert_eq!(
            permissions.request(&secure, Permission::Camera, true, now),
            Decision::Prompt
        );
        let other = url("https://b.test/").origin();
        assert_eq!(
            permissions.request(&other, Permission::Geolocation, true, now),
            Decision::Denied
        );
        assert_eq!(permissions.pending().unwrap().origin(), "https://a.test");
    }

    #[test]
    fn early_clicks_are_ignored_and_answers_are_kept_per_origin() {
        let start = Instant::now();
        let origin = url("https://a.test/").origin();
        let mut permissions = Permissions::default();
        permissions.request(&origin, Permission::Notifications, true, start);
        let early = start + INPUT_PROTECTION / 2;
        assert_eq!(permissions.answer(Answer::Allow, early), None);
        assert!(permissions.pending().is_some());
        let later = start + INPUT_PROTECTION;
        let (_, _, decision) = permissions.answer(Answer::Allow, later).unwrap();
        assert_eq!(decision, Decision::Granted);
        // Remembered for the origin, without activation or a prompt.
        assert_eq!(
            permissions.request(&origin, Permission::Notifications, false, later),
            Decision::Granted
        );
        // Another origin and another permission still ask.
        assert_eq!(
            permissions.request(&origin, Permission::Camera, true, later),
            Decision::Prompt
        );
        permissions.answer(Answer::Block, later + INPUT_PROTECTION);
        assert_eq!(
            permissions.request(&origin, Permission::Camera, true, later),
            Decision::Denied
        );
    }

    #[test]
    fn dismissals_embargo_and_navigation_closes_the_prompt() {
        let now = Instant::now();
        let origin = url("https://a.test/").origin();
        let mut permissions = Permissions::default();
        for _ in 0..EMBARGO_DISMISSALS {
            assert_eq!(
                permissions.request(&origin, Permission::Geolocation, true, now),
                Decision::Prompt
            );
            // A dismissal is accepted at once.
            assert!(permissions.answer(Answer::Dismiss, now).is_some());
        }
        assert_eq!(
            permissions.request(&origin, Permission::Geolocation, true, now),
            Decision::Denied
        );
        permissions.request(&origin, Permission::Microphone, true, now);
        permissions.navigated(now);
        assert!(permissions.pending().is_none());
        assert_eq!(
            permissions.answer(Answer::Allow, now + INPUT_PROTECTION),
            None
        );
    }

    #[test]
    fn clipboard_access_needs_focus_and_activation() {
        let now = Instant::now();
        let origin = url("https://a.test/").origin();
        assert!(Permissions::clipboard_write(&origin, true, true));
        assert!(!Permissions::clipboard_write(&origin, false, true));
        assert!(!Permissions::clipboard_write(&origin, true, false));
        assert!(!Permissions::clipboard_write(
            &url("http://a.test/").origin(),
            true,
            true
        ));
        let mut permissions = Permissions::default();
        assert_eq!(
            permissions.clipboard_read(&origin, true, false, now),
            Decision::Denied
        );
        assert_eq!(
            permissions.clipboard_read(&origin, true, true, now),
            Decision::Prompt
        );
        assert_eq!(
            permissions.pending().unwrap().permission(),
            Permission::ClipboardRead
        );
    }

    fn strip<'a>(prompt: Option<&'a Pending>, tabs: &'a [TabView]) -> Strip<'a> {
        Strip {
            tabs,
            active: 0,
            back: false,
            forward: true,
            loading: false,
            address: AddressView::Committed(address(&url("https://a.test/x"))),
            zoom: 1.0,
            find: None,
            prompt,
            download: None,
            profile: "Default",
            rtl: false,
            theme: theme(),
            site: None,
            suggestions: Vec::new(),
            selected: None,
            bookmarked: false,
            bar: None,
            downloads: None,
            private: false,
            shields_count: None,
            shields: None,
            has_extensions: false,
            extensions: None,
            fullscreen: None,
            language: Language::English,
        }
    }

    #[test]
    fn prompt_buttons_hit_only_while_a_prompt_is_shown() {
        let now = Instant::now();
        let tabs = [TabView {
            title: "a.test".into(),
            loading: false,
            pinned: false,
            group: None,
        }];
        let mut permissions = Permissions::default();
        let plain = strip(None, &tabs);
        assert_eq!(strip_height(&plain), BASE);
        assert!(
            !layout(&plain, 400.0)
                .iter()
                .any(|(r, _)| *r == Region::Allow)
        );
        permissions.request(
            &url("https://a.test/").origin(),
            Permission::Camera,
            true,
            now,
        );
        let prompted = strip(permissions.pending(), &tabs);
        assert_eq!(strip_height(&prompted), BASE + ROW);
        let regions = layout(&prompted, 400.0);
        let at = |wanted: Region| {
            let (_, (x, y, _, _)) = *regions.iter().find(|(r, _)| *r == wanted).unwrap();
            (x + 1.0, y + 1.0)
        };
        let (x, y) = at(Region::Allow);
        assert_eq!(hit(&prompted, 400.0, x, y), Some(Region::Allow));
        let (x, y) = at(Region::Block);
        assert_eq!(hit(&prompted, 400.0, x, y), Some(Region::Block));
        // A tab's close button wins over the tab under it.
        let (x, y) = at(Region::CloseTab(0));
        assert_eq!(hit(&prompted, 400.0, x, y), Some(Region::CloseTab(0)));
        assert_eq!(hit(&prompted, 400.0, 399.0, 200.0), None);
    }

    /// The strip drawn in every theme at 1x, 1.5x and 2x (HAR-03 strip
    /// reftests): the surface, the active tab's accent mark, the origin
    /// plate's raised field and the boundary line land where the tokens
    /// put them. `RUSTIC_STRIP_PNG_DIR` keeps the renderings for review.
    #[test]
    fn strip_reftests_per_theme_and_scale() {
        let tabs = [
            TabView {
                title: "Rustic docs".into(),
                loading: false,
                pinned: false,
                group: None,
            },
            TabView {
                title: "example.org".into(),
                loading: false,
                pinned: false,
                group: None,
            },
        ];
        let width = 720_u32;
        for name in rustic_harness::tokens::ThemeName::ALL {
            let theme = Theme::get(name);
            for scale in [1.0, 1.5, 2.0] {
                for rtl in [false, true] {
                    let mut view = strip(None, &tabs);
                    view.rtl = rtl;
                    view.address = AddressView::Committed(address(&url(
                        "https://docs.rustic.example/harness",
                    )));
                    let html = document_in(&view, width, &theme);
                    let device = (f64::from(width) * scale) as u32;
                    let surface =
                        paint_trusted(html, device, strip_height(&view), scale).expect("paints");
                    if let Some(dir) = std::env::var_os("RUSTIC_STRIP_PNG_DIR") {
                        let png = rustic_raster::encode_png(&surface, usize::MAX).unwrap();
                        let file = format!(
                            "strip-{}-{scale}x{}.png",
                            name.key(),
                            if rtl { "-rtl" } else { "" }
                        );
                        std::fs::write(std::path::Path::new(&dir).join(file), png).unwrap();
                    }
                    let mirror = |x: f64, w: f64| if rtl { f64::from(width) - x - w } else { x };
                    let at = |x: f64, y: f64| {
                        let p = surface
                            .pixel((x * scale) as u32, (y * scale) as u32)
                            .expect("inside");
                        Rgb {
                            r: p.r,
                            g: p.g,
                            b: p.b,
                        }
                    };
                    let what = format!("{name:?} {scale}x rtl={rtl}");
                    // Blank tab row past the tabs.
                    assert_eq!(
                        at(mirror(560.0, 1.0), 18.0),
                        theme.color(Role::Surface),
                        "{what}"
                    );
                    // The active tab's accent mark along its top.
                    let tab = layout(&view, f64::from(width))[0].1;
                    assert_eq!(
                        at(tab.0 + tab.2 / 2.0, tab.1 + 0.6),
                        theme.color(Role::Accent),
                        "{what}"
                    );
                    // The plate's raised field, past its text.
                    let (left, plate_width) = plate_span(&view, f64::from(width));
                    assert_eq!(
                        at(mirror(left + plate_width - 40.0, 1.0), 45.0),
                        theme.color(Role::Raised),
                        "{what}"
                    );
                    // The boundary under the toolbar.
                    assert_eq!(at(360.0, 76.2), theme.color(Role::Boundary), "{what}");
                }
            }
        }
    }

    /// HAR-12: an Arabic interface mirrors the strip and shows the
    /// browser's own words in Arabic; the address stays ASCII and left to
    /// right.
    #[test]
    fn an_arabic_interface_mirrors_the_strip_and_translates_it() {
        let tabs = [TabView {
            title: "a.test".into(),
            loading: false,
            pinned: false,
            group: None,
        }];
        let mut view = strip(None, &tabs);
        view.language = Language::Arabic;
        view.rtl = Language::Arabic.rtl();
        view.address = AddressView::Committed(address(&url("http://a.test/page")));
        view.find = Some(FindView {
            text: "x".into(),
            caret: 1,
            preedit: String::new(),
            result: Some((5, 1)),
        });
        let html = document(&view, 800);
        assert!(html.contains("dir=\"rtl\""));
        assert!(
            html.contains("\u{063a}\u{064a}\u{0631} \u{0622}\u{0645}\u{0646}"),
            "not secure"
        );
        assert!(html.contains("2 \u{0645}\u{0646} 5"), "match count");
        assert!(
            html.contains("<span dir=\"ltr\""),
            "the address stays left to right"
        );
        // The back button sits at the right edge.
        let back = layout(&view, 800.0)
            .into_iter()
            .find(|(r, _)| *r == Region::Back)
            .unwrap()
            .1;
        assert!(back.0 > 700.0, "{back:?}");
        let surface = paint_trusted(html, 800, strip_height(&view), 1.0).unwrap();
        assert_eq!(surface.width(), 800);
    }

    #[test]
    fn the_origin_plate_stresses_the_registrable_domain() {
        let whole = |host: &str, security| plate(host, host, security);
        assert_eq!(
            whole("https://news.bbc.co.uk", Security::Secure),
            ("news.".to_owned(), "bbc.co.uk".to_owned())
        );
        assert_eq!(
            whole("http://login.example.com", Security::NotSecure),
            ("login.".to_owned(), "example.com".to_owned())
        );
        // An elided host keeps its registrable domain whole.
        assert_eq!(
            plate(
                "...ery.long.example.org",
                "https://a.very.long.example.org",
                Security::Secure
            ),
            ("...ery.long.".to_owned(), "example.org".to_owned())
        );
        // Addresses and files have no registrable domain to stress.
        assert_eq!(
            whole("https://127.0.0.1", Security::Secure),
            (String::new(), "127.0.0.1".to_owned())
        );
        assert_eq!(
            whole("file://", Security::File),
            (String::new(), "file://".to_owned())
        );
    }

    #[test]
    fn the_strip_is_drawn_in_the_harness_theme() {
        let tabs = [TabView {
            title: "a.test".into(),
            loading: true,
            pinned: false,
            group: None,
        }];
        let mut view = strip(None, &tabs);
        view.address = AddressView::Committed(address(&url("http://www.a.test/path")));
        view.loading = true;
        let html = document(&view, 600);
        let t = theme();
        for role in [Role::Surface, Role::Raised, Role::Accent, Role::Danger] {
            assert!(html.contains(&t.color(role).to_string()), "{role:?}");
        }
        assert!(html.contains("Not secure"));
        assert!(html.contains("<strong>a.test</strong>"));
        // A secure address says nothing about it.
        view.address = AddressView::Committed(address(&url("https://a.test/")));
        let html = document(&view, 600);
        assert!(!html.contains("Secure") && !html.contains("secure"));
        assert!(!html.contains("https://"));
        let page = message_document("Can't reach a.test", "The connection was refused.");
        assert!(page.contains(&t.color(Role::Accent).to_string()));
    }

    #[test]
    fn the_strip_escapes_what_it_shows_and_renders() {
        let now = Instant::now();
        let shown = Address {
            security: Security::NotSecure,
            host: "http://a.test".into(),
            detail: "/<script>alert(1)</script>\u{202e}".into(),
        };
        let mut permissions = Permissions::default();
        permissions.request(
            &url("https://a.test/").origin(),
            Permission::Camera,
            true,
            now,
        );
        let tabs = [TabView {
            title: "<b>\u{202e}evil</b>".into(),
            loading: true,
            pinned: false,
            group: None,
        }];
        let mut view = strip(permissions.pending(), &tabs);
        view.address = AddressView::Committed(shown);
        view.download = Some("Downloaded <x>.exe".into());
        view.find = Some(FindView {
            text: "<i>".into(),
            caret: 1,
            preedit: "\u{65e5}".into(),
            result: Some((2, 0)),
        });
        let html = document(&view, 1000);
        assert!(!html.contains("<script>") && !html.contains("<x>") && !html.contains("<i></"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(html.is_ascii());
        let height = strip_height(&view);
        assert_eq!(height, BASE + ROW * 3);
        let surface = paint_trusted(document(&view, 200), 400, height, 2.0).unwrap();
        assert_eq!(surface.width(), 400);
        assert_eq!(surface.height(), height * 2);
        let page = paint_trusted(message_document("Oops", "<p>why"), 200, 100, 1.0).unwrap();
        assert_eq!((page.width(), page.height()), (200, 100));
    }
}
