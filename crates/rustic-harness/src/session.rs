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
}
