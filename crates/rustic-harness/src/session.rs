//! The tab model (HAR-02): each tab's session history, load state, zoom
//! steps and find query, and the one-line text fields (the address and
//! the find query) the strip edits.
//!
//! Everything is generic over what an entry shows (`T`), so the broker
//! keeps its own target type (a URL or a local file) while the rules of
//! history, loading and editing live here, tested without a window.

/// Most tabs one window holds.
pub const MAX_TABS: usize = 32;
/// Most session history entries one tab keeps (the oldest are dropped).
pub const MAX_HISTORY: usize = 50;
/// Longest address or find text, in characters.
pub const MAX_FIELD: usize = 2048;
/// The zoom steps, as in other browsers.
pub const ZOOM_LEVELS: [f64; 17] = [
    0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0,
];

/// A zoom change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Zoom {
    /// One step larger.
    In,
    /// One step smaller.
    Out,
    /// Back to 100%.
    Reset,
}

/// The zoom factor after `step` from `zoom` (an off-step factor moves to
/// the nearest step in that direction).
pub fn zoom(zoom: f64, step: Zoom) -> f64 {
    let at = ZOOM_LEVELS
        .iter()
        .position(|&level| level >= zoom - 1e-9)
        .unwrap_or(ZOOM_LEVELS.len() - 1);
    match step {
        Zoom::In => ZOOM_LEVELS[(at + 1).min(ZOOM_LEVELS.len() - 1)],
        Zoom::Out => ZOOM_LEVELS[at.saturating_sub(1)],
        Zoom::Reset => 1.0,
    }
}

/// A tab's load state.
#[derive(Clone, Debug, PartialEq)]
pub enum Load {
    /// Showing its document, or nothing to load.
    Idle,
    /// A navigation or reload is in flight.
    Loading,
    /// The user stopped the load.
    Stopped,
    /// The load failed; the trusted error page shows why.
    Failed(String),
}

/// One session history entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry<T> {
    /// Its identity in its tab (never reused there; the back/forward
    /// cache keys pages by it).
    pub id: u64,
    /// What it shows.
    pub target: T,
    /// Its scroll position, restored on back and forward.
    pub scroll: (f64, f64),
}

/// A tab's session history: at least one entry, at most [`MAX_HISTORY`].
#[derive(Clone, Debug, PartialEq)]
pub struct History<T> {
    entries: Vec<Entry<T>>,
    index: usize,
    next_id: u64,
}

impl<T> History<T> {
    /// A history holding only `first` (entry id 0).
    pub fn new(first: T) -> Self {
        Self {
            entries: vec![Entry {
                id: 0,
                target: first,
                scroll: (0.0, 0.0),
            }],
            index: 0,
            next_id: 1,
        }
    }

    /// The current entry.
    pub fn current(&self) -> &Entry<T> {
        &self.entries[self.index]
    }

    /// The current entry, mutably (its scroll position).
    pub fn current_mut(&mut self) -> &mut Entry<T> {
        &mut self.entries[self.index]
    }

    /// Whether back leads anywhere.
    pub fn can_back(&self) -> bool {
        self.index > 0
    }

    /// Whether forward leads anywhere.
    pub fn can_forward(&self) -> bool {
        self.index + 1 < self.entries.len()
    }

    /// Go back one entry; false (and nothing changes) at the start.
    pub fn back(&mut self) -> bool {
        let can = self.can_back();
        if can {
            self.index -= 1;
        }
        can
    }

    /// Go forward one entry; false (and nothing changes) at the end.
    pub fn forward(&mut self) -> bool {
        let can = self.can_forward();
        if can {
            self.index += 1;
        }
        can
    }

    /// A new navigation: forward entries are dropped, `target` becomes
    /// the current entry, and the oldest entry goes past
    /// [`MAX_HISTORY`].
    pub fn push(&mut self, target: T) {
        self.entries.truncate(self.index + 1);
        let id = self.next_id;
        self.next_id += 1;
        self.entries.push(Entry {
            id,
            target,
            scroll: (0.0, 0.0),
        });
        if self.entries.len() > MAX_HISTORY {
            self.entries.remove(0);
        }
        self.index = self.entries.len() - 1;
    }

    /// Drop the current entry and show the one before it (a navigation
    /// that turned out to be a download); false when it is the first.
    pub fn drop_current(&mut self) -> bool {
        if self.index == 0 {
            return false;
        }
        self.entries.remove(self.index);
        self.index -= 1;
        true
    }

    /// Whether the history still holds the entry `id`.
    pub fn has_entry(&self, id: u64) -> bool {
        self.entries.iter().any(|entry| entry.id == id)
    }

    /// The entries, oldest first.
    pub fn entries(&self) -> &[Entry<T>] {
        &self.entries
    }

    /// The current entry's position (from 0).
    pub fn index(&self) -> usize {
        self.index
    }
}

/// An editing key in a [`LineEdit`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EditKey {
    /// Delete before the caret (or the selection).
    Backspace,
    /// Delete after the caret (or the selection).
    Delete,
    /// Caret one character back (to the start of a selection).
    Left,
    /// Caret one character forward.
    Right,
    /// Caret to the start.
    Home,
    /// Caret to the end.
    End,
}

/// An input-method event for a [`LineEdit`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Composition<'a> {
    /// The text being composed at the caret.
    Preedit(&'a str),
    /// Composed text to insert.
    Commit(&'a str),
    /// The composition ended without text.
    Clear,
}

/// What the strip draws for a field.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FieldView {
    /// The text.
    pub text: String,
    /// The caret, in characters.
    pub caret: usize,
    /// Whether everything is selected.
    pub selected: bool,
    /// The input-method composition at the caret.
    pub preedit: String,
}

/// A one-line text field: the address or the find query.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineEdit {
    text: String,
    /// The caret, in characters.
    caret: usize,
    /// Whether everything is selected (typing replaces it).
    selected: bool,
    /// The IME composition at the caret.
    preedit: String,
}

impl LineEdit {
    /// A field holding `text` (at most [`MAX_FIELD`] characters), all
    /// selected.
    pub fn selected(text: &str) -> Self {
        Self {
            text: text.chars().take(MAX_FIELD).collect(),
            caret: text.chars().count().min(MAX_FIELD),
            selected: true,
            preedit: String::new(),
        }
    }

    /// The text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Select everything (typing replaces it).
    pub fn select_all(&mut self) {
        self.selected = true;
    }

    fn byte(&self, caret: usize) -> usize {
        self.text
            .char_indices()
            .nth(caret)
            .map_or(self.text.len(), |(at, _)| at)
    }

    /// Type `text` at the caret (replacing a selection); control
    /// characters are dropped and the field never grows past
    /// [`MAX_FIELD`].
    pub fn insert(&mut self, text: &str) {
        if self.selected {
            self.text.clear();
            self.caret = 0;
            self.selected = false;
        }
        let room = MAX_FIELD.saturating_sub(self.text.chars().count());
        let typed: String = text
            .chars()
            .filter(|c| !c.is_control())
            .take(room)
            .collect();
        let at = self.byte(self.caret);
        self.text.insert_str(at, &typed);
        self.caret += typed.chars().count();
    }

    /// Apply an editing key.
    pub fn key(&mut self, key: EditKey) {
        let count = self.text.chars().count();
        match key {
            EditKey::Backspace | EditKey::Delete if self.selected => {
                self.text.clear();
                self.caret = 0;
            }
            EditKey::Backspace if self.caret > 0 => {
                let (from, to) = (self.byte(self.caret - 1), self.byte(self.caret));
                self.text.replace_range(from..to, "");
                self.caret -= 1;
            }
            EditKey::Delete if self.caret < count => {
                let (from, to) = (self.byte(self.caret), self.byte(self.caret + 1));
                self.text.replace_range(from..to, "");
            }
            EditKey::Left if self.selected => self.caret = 0,
            EditKey::Left => self.caret = self.caret.saturating_sub(1),
            EditKey::Right => self.caret = (self.caret + 1).min(count),
            EditKey::Home => self.caret = 0,
            EditKey::End => self.caret = count,
            EditKey::Backspace | EditKey::Delete => {}
        }
        self.selected = false;
    }

    /// Apply an input-method event.
    pub fn compose(&mut self, event: Composition<'_>) {
        match event {
            Composition::Preedit(text) => {
                self.preedit = text.chars().filter(|c| !c.is_control()).collect();
            }
            Composition::Commit(text) => {
                self.preedit.clear();
                self.insert(text);
            }
            Composition::Clear => self.preedit.clear(),
        }
    }

    /// What the strip draws.
    pub fn view(&self) -> FieldView {
        FieldView {
            text: self.text.clone(),
            caret: self.caret,
            selected: self.selected,
            preedit: self.preedit.clone(),
        }
    }
}

/// One tab's find query and the page's answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Find {
    /// The query.
    pub field: LineEdit,
    /// The active match (counted from 0).
    pub index: usize,
    /// The match count and active match the page reported, with the
    /// active match's top and bottom in CSS pixels.
    pub result: Option<(usize, usize, f64, f64)>,
}

impl Find {
    /// Move to the next (or previous) match, wrapping; false when there
    /// are no matches.
    pub fn step(&mut self, forward: bool) -> bool {
        let count = self.result.map_or(0, |(count, ..)| count);
        if count == 0 {
            return false;
        }
        self.index = if forward {
            (self.index + 1) % count
        } else {
            (self.index + count - 1) % count
        };
        true
    }

    /// Edit the query; a changed query forgets the page's answer.
    pub fn edit(&mut self, edit: impl FnOnce(&mut LineEdit)) {
        let before = self.field.text().to_owned();
        edit(&mut self.field);
        if self.field.text() != before {
            self.index = 0;
            self.result = None;
        }
    }

    /// Forget the answer (a new load).
    pub fn reset(&mut self) {
        self.result = None;
        self.index = 0;
    }
}

impl<T> History<T> {
    /// A history from saved entries and the current position (clamped);
    /// `None` without entries. Ids are renumbered from 0.
    pub fn restore(targets: Vec<(T, (f64, f64))>, index: usize) -> Option<Self> {
        if targets.is_empty() {
            return None;
        }
        let count = targets.len().min(MAX_HISTORY);
        let skip = targets.len() - count;
        let entries: Vec<Entry<T>> = targets
            .into_iter()
            .skip(skip)
            .enumerate()
            .map(|(id, (target, scroll))| Entry {
                id: id as u64,
                target,
                scroll,
            })
            .collect();
        Some(Self {
            index: index.saturating_sub(skip).min(entries.len() - 1),
            next_id: entries.len() as u64,
            entries,
        })
    }
}

/// The session file's header line.
pub const SESSION_HEADER: &str = "rustic-session 1";

/// Most tabs a saved session restores.
pub const MAX_SAVED_TABS: usize = 100;

/// Most closed tabs kept for reopening.
pub const MAX_CLOSED: usize = 25;

/// Longest group name, in characters.
pub const MAX_GROUP: usize = 40;

/// One tab as a session keeps it: its history as entry labels with
/// their scroll positions, the current entry, whether it is pinned and
/// its group.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedTab {
    /// Workspace membership. Legacy sessions start in Personal.
    pub workspace: usize,
    /// Last focused tab within this workspace.
    pub selected: bool,
    /// Each entry's address text and scroll position, oldest first.
    pub entries: Vec<(String, (f64, f64))>,
    /// The current entry.
    pub index: usize,
    /// Whether the tab is pinned.
    pub pinned: bool,
    /// The tab's group, if any.
    pub group: Option<String>,
}

/// A window's tabs as a session keeps them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SavedSession {
    /// Use the narrow vertical tab rail.
    pub collapsed: bool,
    /// The tabs, left to right (pinned ones first).
    pub tabs: Vec<SavedTab>,
    /// The active tab.
    pub active: usize,
}

fn clean_label(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty() && text.len() <= 4096 && !text.chars().any(char::is_control))
        .then(|| text.to_owned())
}

impl SavedSession {
    /// The session as text: the header, `active N`, then per tab a `tab`
    /// line (`pinned`, `group NAME`) followed by its `entry` lines
    /// (`entry X Y ADDRESS`, `*entry` for the current one).
    pub fn to_text(&self) -> String {
        let mut out = format!("{SESSION_HEADER}\nactive {}\n", self.active);
        if self.collapsed {
            out.push_str("collapsed\n");
        }
        for tab in self.tabs.iter().take(MAX_SAVED_TABS) {
            out.push_str("tab");
            if tab.pinned {
                out.push_str(" pinned");
            }
            if tab.selected {
                out.push_str(" selected");
            }
            if tab.workspace != 0 {
                out.push_str(&format!(" workspace={}", tab.workspace));
            }
            if let Some(group) = &tab.group {
                out.push_str(&format!(" group {group}"));
            }
            out.push('\n');
            for (index, (label, (x, y))) in tab.entries.iter().enumerate() {
                let mark = if index == tab.index { "*" } else { "" };
                out.push_str(&format!("{mark}entry {x} {y} {label}\n"));
            }
        }
        out
    }

    /// Reads a session. Loading is total: a wrong header gives an empty
    /// session, damaged lines are skipped, tabs without entries dropped.
    pub fn from_text(text: &str) -> Self {
        let mut lines = text.lines();
        if lines.next().map(str::trim_end) != Some(SESSION_HEADER) {
            return Self::default();
        }
        let mut session = Self::default();
        let mut active = 0;
        for line in lines {
            if line == "collapsed" {
                session.collapsed = true;
            } else if let Some(n) = line.strip_prefix("active ") {
                active = n.trim().parse().unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("tab") {
                if session.tabs.len() >= MAX_SAVED_TABS {
                    break;
                }
                let rest = rest.trim();
                let pinned = rest.starts_with("pinned");
                let group = rest
                    .split_once("group ")
                    .map(|(_, name)| name.chars().take(MAX_GROUP).collect::<String>())
                    .and_then(|name| clean_label(&name));
                let flags = rest.split_once("group ").map_or(rest, |(prefix, _)| prefix);
                session.tabs.push(SavedTab {
                    workspace: flags
                        .split_whitespace()
                        .find_map(|part| part.strip_prefix("workspace=")?.parse().ok())
                        .unwrap_or(0),
                    selected: flags.split_whitespace().any(|part| part == "selected"),
                    entries: Vec::new(),
                    index: 0,
                    pinned,
                    group,
                });
            } else if let Some((current, rest)) = line
                .strip_prefix("*entry ")
                .map(|r| (true, r))
                .or_else(|| line.strip_prefix("entry ").map(|r| (false, r)))
            {
                let mut parts = rest.splitn(3, ' ');
                let x = parts.next().and_then(|v| v.parse::<f64>().ok());
                let y = parts.next().and_then(|v| v.parse::<f64>().ok());
                let label = parts.next().and_then(clean_label);
                let (Some(x), Some(y), Some(label), Some(tab)) =
                    (x, y, label, session.tabs.last_mut())
                else {
                    continue;
                };
                if tab.entries.len() >= MAX_HISTORY {
                    continue;
                }
                let scroll = (
                    if x.is_finite() { x.max(0.0) } else { 0.0 },
                    if y.is_finite() { y.max(0.0) } else { 0.0 },
                );
                if current {
                    tab.index = tab.entries.len();
                }
                tab.entries.push((label, scroll));
            }
        }
        session.tabs.retain(|tab| !tab.entries.is_empty());
        session.active = active.min(session.tabs.len().saturating_sub(1));
        session
    }
}

/// The zoom file's header line.
pub const ZOOM_HEADER: &str = "rustic-zoom 1";

/// Most sites with a remembered zoom.
pub const MAX_ZOOM_SITES: usize = 2_000;

/// Zoom remembered per site (HAR-10): pages of a site open at the zoom
/// last chosen there; 100% is not stored.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SiteZoom {
    sites: std::collections::BTreeMap<String, f64>,
}

impl SiteZoom {
    /// The zoom for `site` (1.0 when none is kept).
    pub fn get(&self, site: &str) -> f64 {
        self.sites.get(site).copied().unwrap_or(1.0)
    }

    /// Remember `zoom` for `site`; returns whether anything changed.
    pub fn set(&mut self, site: &str, zoom: f64) -> bool {
        if site.is_empty() || !zoom.is_finite() || site.len() > 2048 {
            return false;
        }
        if (zoom - 1.0).abs() < 1e-9 {
            return self.sites.remove(site).is_some();
        }
        if !self.sites.contains_key(site) && self.sites.len() >= MAX_ZOOM_SITES {
            return false;
        }
        let zoom = zoom.clamp(ZOOM_LEVELS[0], ZOOM_LEVELS[ZOOM_LEVELS.len() - 1]);
        self.sites.insert(site.to_owned(), zoom) != Some(zoom)
    }

    /// The zooms as text: `site zoom` lines.
    pub fn to_text(&self) -> String {
        let mut out = format!("{ZOOM_HEADER}\n");
        for (site, zoom) in &self.sites {
            out.push_str(&format!("{site} {zoom}\n"));
        }
        out
    }

    /// Reads zooms; damaged lines are skipped.
    pub fn from_text(text: &str) -> Self {
        let mut out = Self::default();
        let mut lines = text.lines();
        if lines.next().map(str::trim_end) != Some(ZOOM_HEADER) {
            return out;
        }
        for line in lines {
            if let Some((site, zoom)) = line.rsplit_once(' ') {
                if let Ok(zoom) = zoom.parse::<f64>() {
                    if !site.chars().any(|c| c.is_control() || c == ' ') {
                        out.set(site, zoom);
                    }
                }
            }
        }
        out
    }
}

/// Recently closed tabs, most recent last.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClosedTabs {
    stack: Vec<SavedTab>,
}

impl ClosedTabs {
    /// A tab was closed.
    pub fn push(&mut self, tab: SavedTab) {
        self.stack.push(tab);
        if self.stack.len() > MAX_CLOSED {
            self.stack.remove(0);
        }
    }

    /// The most recently closed tab.
    pub fn pop(&mut self) -> Option<SavedTab> {
        self.stack.pop()
    }

    /// How many closed tabs can be reopened.
    pub fn len(&self) -> usize {
        self.stack.len()
    }

    /// Whether none can.
    pub fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_drops_forward_entries_and_keeps_its_bound() {
        let mut h = History::new("a");
        h.push("b");
        h.push("c");
        assert!(h.back());
        assert!(h.back());
        assert!(!h.back());
        assert_eq!(h.current().target, "a");
        h.push("d");
        assert!(!h.can_forward());
        assert_eq!(
            h.entries().iter().map(|e| e.target).collect::<Vec<_>>(),
            ["a", "d"]
        );
        // Ids are never reused.
        assert_eq!(h.current().id, 3);
        for _ in 0..100 {
            h.push("x");
        }
        assert_eq!(h.entries().len(), MAX_HISTORY);
        assert_eq!(h.index(), MAX_HISTORY - 1);
        assert!(!h.has_entry(0));
    }

    #[test]
    fn a_dropped_entry_shows_the_previous_one() {
        let mut h = History::new(1);
        assert!(!h.drop_current());
        h.push(2);
        assert!(h.drop_current());
        assert_eq!(h.current().target, 1);
        assert_eq!(h.entries().len(), 1);
    }

    #[test]
    fn zoom_steps_and_snaps() {
        assert_eq!(zoom(1.0, Zoom::In), 1.1);
        assert_eq!(zoom(1.0, Zoom::Out), 0.9);
        assert_eq!(zoom(5.0, Zoom::In), 5.0);
        assert_eq!(zoom(0.25, Zoom::Out), 0.25);
        assert_eq!(zoom(1.05, Zoom::In), 1.25);
        assert_eq!(zoom(3.3, Zoom::Reset), 1.0);
    }

    #[test]
    fn line_edit_replaces_selection_edits_by_character_and_is_bounded() {
        let mut f = LineEdit::selected("héllo");
        f.insert("ab");
        assert_eq!(f.text(), "ab");
        f.key(EditKey::Home);
        f.insert("é");
        assert_eq!(f.text(), "éab");
        f.key(EditKey::Backspace);
        assert_eq!(f.text(), "ab");
        f.key(EditKey::Delete);
        assert_eq!(f.text(), "b");
        f.insert("\u{7}x\n");
        assert_eq!(f.text(), "xb");
        f.compose(Composition::Preedit("か"));
        assert_eq!(f.view().preedit, "か");
        f.compose(Composition::Commit("仮"));
        assert_eq!(
            f.view(),
            FieldView {
                text: "x仮b".into(),
                caret: 2,
                selected: false,
                preedit: String::new(),
            }
        );
        let mut long = LineEdit::default();
        long.insert(&"y".repeat(MAX_FIELD + 10));
        assert_eq!(long.text().chars().count(), MAX_FIELD);
    }

    #[test]
    fn find_steps_wrap_and_edits_forget_the_answer() {
        let mut find = Find::default();
        assert!(!find.step(true));
        find.result = Some((3, 0, 0.0, 0.0));
        assert!(find.step(false));
        assert_eq!(find.index, 2);
        assert!(find.step(true));
        assert_eq!(find.index, 0);
        find.edit(|field| field.insert("q"));
        assert_eq!(find.result, None);
    }

    #[test]
    fn sessions_round_trip_and_damage_is_dropped() {
        let session = SavedSession {
            collapsed: true,
            tabs: vec![
                SavedTab {
                    workspace: 2,
                    selected: false,
                    entries: vec![
                        ("https://a.example/".into(), (0.0, 0.0)),
                        ("https://a.example/b c".into(), (0.0, 120.5)),
                    ],
                    index: 1,
                    pinned: true,
                    group: Some("Work stuff".into()),
                },
                SavedTab {
                    workspace: 2,
                    selected: false,
                    entries: vec![("rustic://settings".into(), (0.0, 0.0))],
                    index: 0,
                    pinned: false,
                    group: None,
                },
            ],
            active: 1,
        };
        let back = SavedSession::from_text(&session.to_text());
        assert_eq!(back, session);
        let damaged = format!(
            "{}entry nan 3 x\nentry 1 2\ntab\nbogus\nactive 99\n",
            session.to_text()
        );
        let back = SavedSession::from_text(&damaged);
        assert_eq!(back.tabs.len(), 2);
        assert_eq!(back.tabs[1].entries.len(), 2);
        assert_eq!(back.tabs[1].entries[1].1, (0.0, 3.0));
        assert_eq!(back.active, 1);
        assert_eq!(SavedSession::from_text("junk"), SavedSession::default());
        let history = History::restore(back.tabs[0].entries.clone(), back.tabs[0].index).unwrap();
        assert_eq!(history.index(), 1);
        assert_eq!(history.current().scroll, (0.0, 120.5));
        assert!(History::<String>::restore(Vec::new(), 0).is_none());
    }

    #[test]
    fn closed_tabs_are_a_bounded_stack() {
        let mut closed = ClosedTabs::default();
        for n in 0..(MAX_CLOSED + 3) {
            closed.push(SavedTab {
                workspace: 0,
                selected: false,
                entries: vec![(format!("https://{n}.example/"), (0.0, 0.0))],
                index: 0,
                pinned: false,
                group: None,
            });
        }
        assert_eq!(closed.len(), MAX_CLOSED);
        let last = closed.pop().unwrap();
        assert_eq!(
            last.entries[0].0,
            format!("https://{}.example/", MAX_CLOSED + 2)
        );
    }

    #[test]
    fn site_zoom_is_remembered_bounded_and_round_trips() {
        let mut zoom = SiteZoom::default();
        assert!(zoom.set("https://a.example", 1.25));
        assert!(!zoom.set("https://a.example", 1.25));
        assert_eq!(zoom.get("https://a.example"), 1.25);
        assert_eq!(zoom.get("https://b.example"), 1.0);
        assert!(zoom.set("https://b.example", 99.0));
        assert_eq!(zoom.get("https://b.example"), 5.0);
        let back = SiteZoom::from_text(&format!("{}junk\nx y z\n", zoom.to_text()));
        assert_eq!(back, zoom);
        assert!(zoom.set("https://a.example", 1.0));
        assert_eq!(zoom.get("https://a.example"), 1.0);
    }
}
