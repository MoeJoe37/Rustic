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

use std::collections::HashMap;
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use rustic_harness::tokens::{self, Role, Theme, metrics};

use rustic_engine::Engine;
use rustic_net::csp::CspList;
use rustic_style::FetchError;
use rustic_url::{Origin, Url};

use crate::loader::{self, LoaderLimits};
use crate::network::{ResourceKind, Session, SessionDocument};

/// The address row's height in CSS pixels.
pub const ROW: u32 = 28;

/// How long a new prompt ignores clicks on its buttons.
pub const INPUT_PROTECTION: Duration = Duration::from_millis(500);

/// Dismissals after which an origin's requests are denied unprompted.
pub const EMBARGO_DISMISSALS: u8 = 3;

/// Characters a CSS pixel of width holds in the strip's 13px monospace
/// text (about 7.8px per character), rounded down.
const CHARACTER_WIDTH: f64 = 8.0;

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

/// A capability a page must ask the user for.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Permission {
    /// Notifications.
    Notifications,
    /// Geolocation.
    Geolocation,
    /// The camera.
    Camera,
    /// The microphone.
    Microphone,
    /// Reading the clipboard.
    ClipboardRead,
}

impl Permission {
    /// The prompt's wording.
    pub fn label(self) -> &'static str {
        match self {
            Self::Notifications => "show notifications",
            Self::Geolocation => "know your location",
            Self::Camera => "use your camera",
            Self::Microphone => "use your microphone",
            Self::ClipboardRead => "see text and images copied to the clipboard",
        }
    }
}

/// The verdict for one request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    /// Allowed.
    Granted,
    /// Refused (by the user or by policy).
    Denied,
    /// Waiting for the user's answer in the prompt.
    Prompt,
}

/// The user's answer to a prompt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Answer {
    /// The Allow button.
    Allow,
    /// The Block button.
    Block,
    /// Closed without choosing (Escape, or a navigation).
    Dismiss,
}

/// The prompt on screen.
#[derive(Clone, Debug)]
pub struct Pending {
    origin: Origin,
    permission: Permission,
    shown: Instant,
}

impl Pending {
    /// The asking origin, serialized (ASCII).
    pub fn origin(&self) -> String {
        printable(&self.origin.serialize())
    }

    /// What it asks for.
    pub fn permission(&self) -> Permission {
        self.permission
    }
}

/// The session's permission decisions (never stored on disk).
#[derive(Debug, Default)]
pub struct Permissions {
    decided: HashMap<(String, Permission), bool>,
    dismissed: HashMap<(String, Permission), u8>,
    pending: Option<Pending>,
}

impl Permissions {
    /// The prompt on screen, if any.
    pub fn pending(&self) -> Option<&Pending> {
        self.pending.as_ref()
    }

    /// A page of `origin` asks for `permission`; `activation` is whether
    /// the broker saw transient user activation for it.
    pub fn request(
        &mut self,
        origin: &Origin,
        permission: Permission,
        activation: bool,
        now: Instant,
    ) -> Decision {
        if origin.is_opaque() || !rustic_net::mixed_content::is_secure_context(origin, None) {
            return Decision::Denied;
        }
        let key = (origin.serialize(), permission);
        if let Some(&granted) = self.decided.get(&key) {
            return if granted {
                Decision::Granted
            } else {
                Decision::Denied
            };
        }
        if self.dismissed.get(&key).copied().unwrap_or(0) >= EMBARGO_DISMISSALS
            || !activation
            || self.pending.is_some()
        {
            return Decision::Denied;
        }
        self.pending = Some(Pending {
            origin: origin.clone(),
            permission,
            shown: now,
        });
        Decision::Prompt
    }

    /// The user answered the prompt. A button press inside
    /// [`INPUT_PROTECTION`] is ignored (`None`, the prompt stays); a
    /// dismissal always closes it.
    pub fn answer(
        &mut self,
        answer: Answer,
        now: Instant,
    ) -> Option<(Origin, Permission, Decision)> {
        let pending = self.pending.as_ref()?;
        if answer != Answer::Dismiss
            && now.saturating_duration_since(pending.shown) < INPUT_PROTECTION
        {
            return None;
        }
        let pending = self.pending.take()?;
        let key = (pending.origin.serialize(), pending.permission);
        let decision = match answer {
            Answer::Allow => {
                self.decided.insert(key, true);
                Decision::Granted
            }
            Answer::Block => {
                self.decided.insert(key, false);
                Decision::Denied
            }
            Answer::Dismiss => {
                let count = self.dismissed.entry(key).or_insert(0);
                *count = count.saturating_add(1);
                Decision::Denied
            }
        };
        Some((pending.origin, pending.permission, decision))
    }

    /// The window committed a new document: its predecessor's prompt
    /// closes unanswered (counted as a dismissal), so no answer can land on
    /// another origin.
    pub fn navigated(&mut self, now: Instant) {
        if self.pending.is_some() {
            let _ = self.answer(Answer::Dismiss, now);
        }
    }

    /// Clipboard writes need transient activation and a focused window;
    /// they never prompt.
    pub fn clipboard_write(origin: &Origin, activation: bool, focused: bool) -> bool {
        !origin.is_opaque()
            && rustic_net::mixed_content::is_secure_context(origin, None)
            && activation
            && focused
    }

    /// Clipboard reads also need a focused window, then the permission.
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
}

/// One tab as the strip shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TabView {
    /// Its title (the address, for now: pages cannot set the strip's
    /// text).
    pub title: String,
    /// Whether it is loading.
    pub loading: bool,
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
}

/// The strip's height in CSS pixels for these rows.
pub fn strip_height(strip: &Strip<'_>) -> u32 {
    let rows = 2
        + u32::from(strip.find.is_some())
        + u32::from(strip.prompt.is_some())
        + u32::from(strip.download.is_some());
    ROW * rows
}

/// Where everything clickable is, for a strip `width` CSS pixels wide.
pub fn layout(strip: &Strip<'_>, width: f64) -> Vec<(Region, Rect)> {
    let mut regions = Vec::new();
    let row = f64::from(ROW);
    let (button, gap, inner) = (22.0, 4.0, 20.0);
    // Row 1: tabs, the new-tab button, the profile label on the right.
    let profile = (strip.profile.chars().count().min(24) as f64 + 2.0) * CHARACTER_WIDTH;
    let room = (width - profile - button - 2.0 * gap).max(0.0);
    let count = strip.tabs.len().max(1) as f64;
    let tab = (room / count).clamp(24.0, 200.0);
    let mut x = gap;
    for index in 0..strip.tabs.len() {
        regions.push((Region::Tab(index), (x, 4.0, tab - 2.0, row - 4.0)));
        regions.push((Region::CloseTab(index), (x + tab - 20.0, 7.0, 16.0, 16.0)));
        x += tab;
    }
    regions.push((Region::NewTab, (x + 2.0, 4.0, button, inner)));
    // Row 2: back, forward, reload/stop, the address, the zoom level.
    let top = row + 4.0;
    regions.push((Region::Back, (gap, top, button, inner)));
    regions.push((Region::Forward, (gap * 2.0 + button, top, button, inner)));
    regions.push((Region::Reload, (gap * 3.0 + button * 2.0, top, 48.0, inner)));
    let zoom = 48.0;
    let address_left = gap * 4.0 + button * 2.0 + 48.0;
    let address_width = (width - address_left - zoom - gap * 2.0).max(0.0);
    regions.push((Region::Address, (address_left, top, address_width, inner)));
    regions.push((
        Region::Zoom,
        (address_left + address_width + gap, top, zoom, inner),
    ));
    let mut next = row * 2.0;
    if strip.find.is_some() {
        let top = next + 4.0;
        let field = (width * 0.4).clamp(80.0, 320.0);
        regions.push((Region::FindField, (gap, top, field, inner)));
        let after = gap * 2.0 + field + 96.0;
        regions.push((Region::FindPrevious, (after, top, button, inner)));
        regions.push((Region::FindNext, (after + button + gap, top, button, inner)));
        regions.push((
            Region::FindClose,
            ((width - button - gap).max(0.0), top, button, inner),
        ));
        next += row;
    }
    if strip.prompt.is_some() {
        let (wide, top) = (64.0, next + 4.0);
        let allow_left = (width - wide - 8.0).max(0.0);
        let block_left = (allow_left - wide - 8.0).max(0.0);
        regions.push((Region::Block, (block_left, top, wide, inner)));
        regions.push((Region::Allow, (allow_left, top, wide, inner)));
        next += row;
    }
    if strip.download.is_some() {
        regions.push((
            Region::DownloadClose,
            ((width - button - gap).max(0.0), next + 4.0, button, inner),
        ));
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

fn boxed(rect: Rect, label: &str, extra: &str) -> String {
    let (left, top, w, h) = rect;
    format!(
        "<span style=\"left:{left}px;top:{top}px;width:{}px;height:{}px;{extra}\">{}</span>",
        (w - 2.0).max(0.0),
        (h - 2.0).max(0.0),
        escape(label)
    )
}

/// A button whose label is markup the strip wrote itself (an entity for
/// a glyph), not text from anywhere else.
fn glyph_button(rect: Rect, glyph: &str, label: &str, extra: &str) -> String {
    let (left, top, w, h) = rect;
    format!(
        "<span title=\"{}\" style=\"left:{left}px;top:{top}px;width:{}px;height:{}px;{extra}\">{glyph}</span>",
        escape(label),
        (w - 2.0).max(0.0),
        (h - 2.0).max(0.0),
    )
}

/// The strip as an HTML document `width` CSS pixels wide, in the
/// harness theme's colours.
pub fn document(strip: &Strip<'_>, width: u32) -> String {
    let t = theme();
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
    let width_f = f64::from(width);
    let regions = layout(strip, width_f);
    let at = |wanted: Region| {
        regions
            .iter()
            .find(|(region, _)| *region == wanted)
            .map(|&(_, rect)| rect)
    };
    let height = strip_height(strip);
    let mut html = format!(
        "<!doctype html><html><head><meta charset=utf-8><style>\
         html,body{{margin:0;background:{surface};color:{ink};}}\
         div{{position:absolute;left:0;width:{width}px;height:{ROW}px;\
         font:13px/{ROW}px system-ui,sans-serif;white-space:pre;overflow:hidden;}}\
         b{{font-weight:normal;color:{ink};}} i{{font-style:normal;color:{muted};}}\
         strong{{font-weight:500;color:{ink};}}\
         span{{position:absolute;height:20px;font:13px/20px system-ui,sans-serif;text-align:center;\
         border:1px solid transparent;border-radius:{radius}px;background:transparent;color:{ink};\
         overflow:hidden;white-space:pre;}}\
         </style></head><body style=\"height:{height}px\">\
         <div style=\"top:0;\"></div>"
    );
    for (index, tab) in strip.tabs.iter().enumerate() {
        let Some(rect) = at(Region::Tab(index)) else {
            continue;
        };
        let room = ((rect.2 - 28.0) / CHARACTER_WIDTH).floor().max(0.0) as usize;
        let title = escape(&fit(&tab.title, room));
        // Loading shows as a small accent dot before the title.
        let dot = if tab.loading {
            format!("<em style=\"font-style:normal;color:{accent}\">&#8226; </em>")
        } else {
            String::new()
        };
        let (left, top, w, h) = rect;
        let style = if index == strip.active {
            format!(
                "background:{raised};color:{ink};border-top:2px solid {accent};\
                 border-radius:{radius}px {radius}px 0 0;"
            )
        } else {
            format!("background:{sunken};color:{muted};border-radius:{radius}px {radius}px 0 0;")
        };
        let _ = write!(
            html,
            "<span style=\"left:{left}px;top:{top}px;width:{}px;height:{}px;text-align:left;\
             padding-left:8px;{style}\">{dot}{title}</span>",
            (w - 10.0).max(0.0),
            (h - 2.0).max(0.0),
        );
        if let Some(close) = at(Region::CloseTab(index)) {
            html.push_str(&glyph_button(close, "&#215;", "Close tab", ""));
        }
    }
    if let Some(rect) = at(Region::NewTab) {
        html.push_str(&glyph_button(rect, "+", "New tab", ""));
    }
    let profile = fit(strip.profile, 24);
    if !profile.is_empty() {
        let _ = write!(
            html,
            "<div style=\"top:0;left:auto;right:0;width:{}px;text-align:right;\"><i>{} </i></div>",
            (profile.chars().count() as f64 + 2.0) * CHARACTER_WIDTH,
            escape(&profile)
        );
    }
    // The toolbar, and under it the boundary: the line of trust between
    // the strip and the page. While the page loads, the boundary carries
    // an accent progress line instead of a spinner.
    let _ = write!(
        html,
        "<div style=\"top:{ROW}px;background:{surface};border-bottom:1px solid {boundary};\"></div>"
    );
    if strip.loading {
        let _ = write!(
            html,
            "<div style=\"top:{}px;height:2px;width:{}px;background:{accent};\"></div>",
            ROW * 2 - 2,
            (width_f * 0.35).round()
        );
    }
    let dim = |enabled: bool| {
        if enabled {
            String::new()
        } else {
            format!("color:{muted};")
        }
    };
    if let Some(rect) = at(Region::Back) {
        html.push_str(&glyph_button(rect, "&#8249;", "Back", &dim(strip.back)));
    }
    if let Some(rect) = at(Region::Forward) {
        html.push_str(&glyph_button(
            rect,
            "&#8250;",
            "Forward",
            &dim(strip.forward),
        ));
    }
    if let Some(rect) = at(Region::Reload) {
        html.push_str(&boxed(
            rect,
            if strip.loading { "Stop" } else { "Reload" },
            "",
        ));
    }
    if let Some(rect) = at(Region::Address) {
        let (left, top, w, h) = rect;
        let room = ((w - 12.0) / CHARACTER_WIDTH).floor().max(0.0) as usize;
        let inner = match &strip.address {
            AddressView::Committed(address) => {
                // The origin plate: no lock for the normal, secure case;
                // "Not secure" in danger red before the plate otherwise.
                let badge = match address.security {
                    Security::NotSecure => "Not secure",
                    Security::Secure | Security::File | Security::Opaque => "",
                };
                let badge_chars = if badge.is_empty() { 0 } else { badge.len() + 2 };
                let (host, detail) = elide(address, room.saturating_sub(badge_chars));
                let (prefix, domain) = plate(&host, &address.host, address.security);
                let mut plate_html = String::new();
                if !badge.is_empty() {
                    let _ = write!(
                        plate_html,
                        "<em style=\"font-style:normal;color:{danger}\">{badge}</em>  "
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
            } => {
                if *selected && preedit.is_empty() {
                    format!(
                        "<b style=\"background:{accent};color:{accent_ink}\">{}</b>",
                        escape(&fit(text, room))
                    )
                } else {
                    edited(text, *caret, preedit, room)
                }
            }
        };
        let border = if matches!(strip.address, AddressView::Editing { .. }) {
            format!("border:2px solid {focus};")
        } else {
            format!("border:1px solid {sunken};")
        };
        let _ = write!(
            html,
            "<span style=\"left:{left}px;top:{top}px;width:{}px;height:{}px;text-align:left;\
             background:{raised};{border}\"> {inner}</span>",
            (w - 2.0).max(0.0),
            (h - 2.0).max(0.0),
        );
    }
    if let Some(rect) = at(Region::Zoom) {
        // Only a zoom other than 100% is worth the space.
        let percent = (strip.zoom * 100.0).round();
        let label = if (percent - 100.0).abs() < 0.5 {
            String::new()
        } else {
            format!("{percent}%")
        };
        html.push_str(&boxed(rect, &label, &format!("color:{muted};")));
    }
    let mut next = ROW * 2;
    if let Some(find) = &strip.find {
        let _ = write!(
            html,
            "<div style=\"top:{next}px;background:{surface};border-bottom:1px solid {boundary};\"></div>"
        );
        if let Some(rect) = at(Region::FindField) {
            let (left, top, w, h) = rect;
            let room = ((w - 12.0) / CHARACTER_WIDTH).floor().max(0.0) as usize;
            let _ = write!(
                html,
                "<span style=\"left:{left}px;top:{top}px;width:{}px;height:{}px;text-align:left;\
                 background:{raised};border:2px solid {focus};\"> {}</span>",
                (w - 2.0).max(0.0),
                (h - 2.0).max(0.0),
                edited(&find.text, find.caret, &find.preedit, room)
            );
            let result = match find.result {
                Some((0, _)) => "No matches".to_owned(),
                Some((count, active)) => format!("{} of {count}", active + 1),
                None => String::new(),
            };
            if !result.is_empty() {
                let _ = write!(
                    html,
                    "<div style=\"top:{next}px;left:{}px;width:92px;\"><i>{}</i></div>",
                    left + w + 6.0,
                    escape(&result)
                );
            }
        }
        for (region, glyph, label) in [
            (Region::FindPrevious, "&#8963;", "Previous match"),
            (Region::FindNext, "&#8964;", "Next match"),
            (Region::FindClose, "&#215;", "Close find bar"),
        ] {
            if let Some(rect) = at(region) {
                html.push_str(&glyph_button(rect, glyph, label, ""));
            }
        }
        next += ROW;
    }
    if let Some(pending) = strip.prompt {
        let block = at(Region::Block).map_or(0.0, |rect| rect.0);
        let room = ((block - 16.0) / CHARACTER_WIDTH).floor().max(0.0) as usize;
        // The prompt names the origin that asked, which the plate above
        // shows too; a warning bar on its start edge marks it as needing
        // an answer.
        let origin = pending.origin();
        let ask = format!(" {origin} wants to {}", pending.permission().label());
        let ask: String = ask.chars().take(room).collect();
        let _ = write!(
            html,
            "<div style=\"top:{next}px;background:{raised};border-left:4px solid {warning};\
             border-bottom:1px solid {boundary};\"><b>{}</b></div>",
            escape(&ask)
        );
        for (region, label) in [(Region::Block, "Block"), (Region::Allow, "Allow")] {
            if let Some(rect) = at(region) {
                let style = if region == Region::Allow {
                    format!("background:{accent};color:{accent_ink};")
                } else {
                    format!("background:{sunken};")
                };
                html.push_str(&boxed(rect, label, &style));
            }
        }
        next += ROW;
    }
    if let Some(download) = &strip.download {
        let room = ((width_f - 40.0) / CHARACTER_WIDTH).floor().max(0.0) as usize;
        let _ = write!(
            html,
            "<div style=\"top:{next}px;background:{raised};border-bottom:1px solid {boundary};\"><b> {}</b></div>",
            escape(&fit(download, room))
        );
        if let Some(rect) = at(Region::DownloadClose) {
            html.push_str(&glyph_button(rect, "&#215;", "Close", ""));
        }
    }
    html.push_str("</body></html>");
    html
}

/// A trusted page the browser shows in place of a document (a load
/// error, a refused download, an empty tab): a heading and a detail line,
/// escaped printable ASCII, in the harness theme.
pub fn message_document(heading: &str, detail: &str) -> String {
    let t = theme();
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
    loader::render_list(&parsed, std::path::Path::new("about:blank"), limits, view)
        .map(|(_, surface)| surface)
        .map_err(|error| format!("cannot draw the browser's own UI: {error}"))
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
        }
    }

    #[test]
    fn prompt_buttons_hit_only_while_a_prompt_is_shown() {
        let now = Instant::now();
        let tabs = [TabView {
            title: "a.test".into(),
            loading: false,
        }];
        let mut permissions = Permissions::default();
        let plain = strip(None, &tabs);
        assert_eq!(strip_height(&plain), ROW * 2);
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
        assert_eq!(strip_height(&prompted), ROW * 3);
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
        assert_eq!(height, ROW * 5);
        let surface = paint_trusted(document(&view, 200), 400, height, 2.0).unwrap();
        assert_eq!(surface.width(), 400);
        assert_eq!(surface.height(), height * 2);
        let page = paint_trusted(message_document("Oops", "<p>why"), 200, 100, 1.0).unwrap();
        assert_eq!((page.width(), page.height()), (200, 100));
    }
}
