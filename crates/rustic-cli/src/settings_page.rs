//! `rustic://settings` (HAR-04): the settings page, a trusted document the
//! broker draws and hit-tests itself, like the strip. It runs no script;
//! every control is a region of [`layout`] that [`PageState::click`]
//! turns into a [`Settings`] change.
//!
//! Sections come in schema order with a search box (`settings::search`),
//! each row is label, help, control and a "Reset" action once changed. A
//! key set by administrator policy shows "Managed by your organization"
//! and offers no control. Validation messages come from the harness's
//! `Invalid` and are shown under the row they belong to.

use std::fmt::Write as _;

use rustic_harness::session::{EditKey, LineEdit};
use rustic_harness::settings::{self, Definition, Kind, Section, Settings, Value};
use rustic_harness::tokens::{Role, Theme, metrics};

use crate::chrome::Rect;

/// The page's side margin.
const MARGIN: f64 = 48.0;
/// Widest content column.
const MAX_CONTENT: f64 = 760.0;
/// Where the search box starts.
const SEARCH_TOP: f64 = 84.0;
/// Where the first section starts.
const LIST_TOP: f64 = 140.0;
/// A section heading's band.
const SECTION: f64 = 44.0;
/// One setting's row.
const ROW: f64 = 68.0;
/// The control column's width.
const CONTROL: f64 = 176.0;
/// A small square button.
const BUTTON: f64 = 28.0;
/// Average character width of 13-14px UI text, for fitting it.
const CHARACTER_WIDTH: f64 = 6.8;

/// What a click on the page can hit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Hit {
    /// The search box.
    Search,
    /// A switch.
    Toggle(&'static str),
    /// The previous choice.
    PreviousChoice(&'static str),
    /// The next choice.
    NextChoice(&'static str),
    /// One step down.
    Decrement(&'static str),
    /// One step up.
    Increment(&'static str),
    /// A text setting's field.
    EditText(&'static str),
    /// Back to the default.
    Reset(&'static str),
    /// Make Rustic the default browser.
    MakeDefault,
}

/// Which field of the page has the keyboard.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum Field {
    /// None.
    #[default]
    None,
    /// The search box.
    Search,
    /// A text setting, with its draft.
    Text(&'static str, LineEdit),
}

/// The page's own state: the search query, the field being edited and
/// the last refused value.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PageState {
    /// The search box.
    pub search: LineEdit,
    /// The field with the keyboard.
    pub field: Field,
    /// A refused value: the key and what to do.
    pub message: Option<(&'static str, String)>,
}

/// What the page lists for `query`: each section with its settings, in
/// schema order.
fn listed(query: &str) -> Vec<(Section, Vec<&'static Definition>)> {
    let mut out: Vec<(Section, Vec<&'static Definition>)> = Vec::new();
    for def in settings::search(query) {
        match out.last_mut() {
            Some((section, defs)) if *section == def.section => defs.push(def),
            _ => out.push((def.section, vec![def])),
        }
    }
    out
}

/// The content column's left edge and width on a page `width` CSS pixels
/// wide.
fn column(width: f64) -> (f64, f64) {
    (MARGIN, (width - 2.0 * MARGIN).clamp(0.0, MAX_CONTENT))
}

/// One step of an integer setting: tens for wide ranges.
fn step(min: i64, max: i64) -> i64 {
    if max - min >= 100 { 10 } else { 1 }
}

/// A choice word as the page shows it: "high-contrast" is "High contrast".
fn choice_label(word: &str) -> String {
    let spaced = word.replace(['-', '_'], " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Every clickable region in page coordinates (before scrolling), and
/// the page's full height.
pub fn layout(settings: &Settings, state: &PageState, width: f64) -> (Vec<(Hit, Rect)>, f64) {
    let (left, content) = column(width);
    let mut hits = vec![
        (
            Hit::Search,
            (
                left,
                SEARCH_TOP,
                content.min(420.0),
                f64::from(metrics::ADDRESS_HEIGHT),
            ),
        ),
        (
            Hit::MakeDefault,
            (left + content - 208.0, 34.0, 208.0, 32.0),
        ),
    ];
    let control_left = left + content - CONTROL;
    let mut y = LIST_TOP;
    for (_, defs) in listed(state.search.text()) {
        y += SECTION;
        for def in defs {
            let key = def.key;
            let top = y + (ROW - BUTTON) / 2.0;
            if !settings.is_locked(key) {
                match def.kind {
                    Kind::Bool => hits.push((
                        Hit::Toggle(key),
                        (control_left + CONTROL - 48.0, top, 48.0, BUTTON),
                    )),
                    Kind::Choice(_) => {
                        hits.push((
                            Hit::PreviousChoice(key),
                            (control_left, top, BUTTON, BUTTON),
                        ));
                        hits.push((
                            Hit::NextChoice(key),
                            (control_left + CONTROL - BUTTON, top, BUTTON, BUTTON),
                        ));
                    }
                    Kind::Integer { .. } => {
                        hits.push((Hit::Decrement(key), (control_left, top, BUTTON, BUTTON)));
                        hits.push((
                            Hit::Increment(key),
                            (control_left + CONTROL - BUTTON, top, BUTTON, BUTTON),
                        ));
                    }
                    Kind::Text { .. } => {
                        hits.push((Hit::EditText(key), (control_left, top, CONTROL, BUTTON)));
                    }
                }
                if settings.is_changed(key) {
                    hits.push((Hit::Reset(key), (control_left - 64.0, top, 56.0, BUTTON)));
                }
            }
            y += ROW;
            if state.message.as_ref().is_some_and(|(k, _)| *k == key) {
                y += 20.0;
            }
        }
    }
    (hits, y + 48.0)
}

/// What a click at page coordinates hits.
pub fn hit(settings: &Settings, state: &PageState, width: f64, x: f64, y: f64) -> Option<Hit> {
    layout(settings, state, width)
        .0
        .into_iter()
        .find(|&(_, (l, t, w, h))| x >= l && x < l + w && y >= t && y < t + h)
        .map(|(hit, _)| hit)
}

impl PageState {
    /// Apply a click on `hit`; returns the key whose value changed.
    pub fn click(&mut self, settings: &mut Settings, hit: Hit) -> Option<&'static str> {
        self.message = None;
        let new_value = |settings: &Settings, key: &str| -> Option<String> {
            let def = settings::definition(key)?;
            let value = settings.get(key)?;
            Some(match (hit, def.kind, value) {
                (Hit::Toggle(_), _, Value::Bool(on)) => (!on).to_string(),
                (
                    Hit::NextChoice(_) | Hit::PreviousChoice(_),
                    Kind::Choice(words),
                    Value::Text(now),
                ) => {
                    let at = words.iter().position(|w| *w == now).unwrap_or(0);
                    let len = words.len();
                    let next = if matches!(hit, Hit::NextChoice(_)) {
                        (at + 1) % len
                    } else {
                        (at + len - 1) % len
                    };
                    words[next].to_owned()
                }
                (
                    Hit::Increment(_) | Hit::Decrement(_),
                    Kind::Integer { min, max },
                    Value::Integer(n),
                ) => {
                    let delta = step(min, max);
                    let moved = if matches!(hit, Hit::Increment(_)) {
                        n.saturating_add(delta)
                    } else {
                        n.saturating_sub(delta)
                    };
                    moved.clamp(min, max).to_string()
                }
                _ => return None,
            })
        };
        match hit {
            Hit::MakeDefault => None,
            Hit::Search => {
                self.field = Field::Search;
                None
            }
            Hit::EditText(key) => {
                let now = settings.text(key).unwrap_or_default();
                self.field = Field::Text(key, LineEdit::selected(&now));
                None
            }
            Hit::Reset(key) => {
                self.field = Field::None;
                settings.reset(key).ok().map(|()| key)
            }
            Hit::Toggle(key)
            | Hit::NextChoice(key)
            | Hit::PreviousChoice(key)
            | Hit::Increment(key)
            | Hit::Decrement(key) => {
                self.field = Field::None;
                let text = new_value(settings, key)?;
                match settings.set(key, &text) {
                    Ok(()) => Some(key),
                    Err(error) => {
                        self.message = Some((key, error.to_string()));
                        None
                    }
                }
            }
        }
    }

    /// Whether a field of the page takes typing.
    pub fn editing(&self) -> bool {
        self.field != Field::None
    }

    /// Typed text for the field with the keyboard.
    pub fn text(&mut self, text: &str) {
        match &mut self.field {
            Field::Search => self.search.insert(text),
            Field::Text(_, draft) => draft.insert(text),
            Field::None => {}
        }
    }

    /// An editing key for the field with the keyboard.
    pub fn key(&mut self, key: EditKey) {
        match &mut self.field {
            Field::Search => self.search.key(key),
            Field::Text(_, draft) => draft.key(key),
            Field::None => {}
        }
    }

    /// Enter: commit a text setting's draft (a refused one stays open
    /// with its message); returns the key that changed.
    pub fn commit(&mut self, settings: &mut Settings) -> Option<&'static str> {
        let Field::Text(key, draft) = &self.field else {
            self.field = Field::None;
            return None;
        };
        let key = *key;
        match settings.set(key, draft.text()) {
            Ok(()) => {
                self.field = Field::None;
                self.message = None;
                Some(key)
            }
            Err(error) => {
                self.message = Some((key, error.to_string()));
                None
            }
        }
    }

    /// Escape: leave the field without changing anything.
    pub fn cancel(&mut self) {
        self.field = Field::None;
        self.message = None;
    }
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if c.is_ascii_graphic() || c == ' ' => out.push(c),
            _ => out.push('?'),
        }
    }
    out
}

fn fit(text: &str, width: f64) -> String {
    let room = (width / CHARACTER_WIDTH).floor().max(0.0) as usize;
    if text.chars().count() <= room {
        return text.to_owned();
    }
    let keep: String = text.chars().take(room.saturating_sub(3)).collect();
    format!("{keep}...")
}

/// The page as a document `width` by `height` CSS pixels, scrolled down
/// by `scroll` (clamped to the content), in `theme`.
pub fn document(
    settings: &Settings,
    state: &PageState,
    width: f64,
    height: f64,
    scroll: f64,
    theme: &Theme,
) -> String {
    let surface = theme.color(Role::Surface);
    let raised = theme.color(Role::Raised);
    let sunken = theme.color(Role::Sunken);
    let ink = theme.color(Role::Ink);
    let muted = theme.color(Role::InkMuted);
    let accent = theme.color(Role::Accent);
    let boundary = theme.color(Role::Boundary);
    let focus = theme.color(Role::Focus);
    let danger = theme.color(Role::Danger);
    let radius = metrics::RADIUS_CONTROL;
    let (hits, total) = layout(settings, state, width);
    let scroll = scroll.clamp(0.0, (total - height).max(0.0));
    let (left, content) = column(width);
    let control_left = left + content - CONTROL;
    let mut html = format!(
        "<!doctype html><html><head><meta charset=utf-8><style>\
         html,body{{margin:0;background:{surface};color:{ink};}}\
         p,h1,h2,span{{position:absolute;margin:0;white-space:pre;overflow:hidden;\
         font:14px system-ui,sans-serif;}}\
         h1{{font:500 20px/28px system-ui,sans-serif;}}\
         h2{{font:500 15px/20px system-ui,sans-serif;color:{accent};}}\
         span{{box-sizing:border-box;text-align:center;border-radius:{radius}px;}}\
         </style></head><body style=\"height:{height}px;overflow:hidden\">\
         <main aria-label=\"Settings\" style=\"position:absolute;left:0;top:{}px;width:{width}px;height:{total}px\">",
        -scroll
    );
    let _ = write!(
        html,
        "<h1 style=\"left:{left}px;top:36px;width:{content}px;height:28px\">Settings</h1>"
    );
    if let Some(&(_, (l, t, w, h))) = hits.iter().find(|(hit, _)| *hit == Hit::MakeDefault) {
        let _ = write!(
            html,
            "<span role=\"button\" tabindex=\"0\" style=\"left:{l}px;top:{t}px;width:{w}px;height:{h}px;line-height:{h}px;\
             background:{raised};border:1px solid {sunken};color:{accent}\">Make default browser</span>"
        );
    }
    // The search box.
    if let Some(&(_, (l, t, w, h))) = hits.iter().find(|(hit, _)| *hit == Hit::Search) {
        let searching = state.field == Field::Search;
        let border = if searching {
            format!("2px solid {focus}")
        } else {
            format!("1px solid {boundary}")
        };
        let text = state.search.text();
        let shown = if text.is_empty() && !searching {
            format!("<i style=\"font-style:normal;color:{muted}\">Search settings</i>")
        } else {
            let caret = if searching {
                format!("<b style=\"border-left:2px solid {focus}\">&#8203;</b>")
            } else {
                String::new()
            };
            format!("{}{caret}", escape(&fit(text, w - 24.0)))
        };
        let _ = write!(
            html,
            "<span role=\"searchbox\" tabindex=\"0\" aria-label=\"Search settings\" style=\"left:{l}px;top:{t}px;width:{w}px;height:{h}px;line-height:{}px;\
             text-align:left;padding-left:12px;background:{raised};border:{border}\">{shown}</span>",
            h - 4.0
        );
    }
    let lists = listed(state.search.text());
    if lists.is_empty() {
        let _ = write!(
            html,
            "<p style=\"left:{left}px;top:{LIST_TOP}px;width:{content}px;height:24px;color:{muted}\">\
             No setting matches. Try fewer words.</p>"
        );
    }
    let at = |wanted: Hit| {
        hits.iter()
            .find(|(hit, _)| *hit == wanted)
            .map(|&(_, rect)| rect)
    };
    let mut y = LIST_TOP;
    for (section, defs) in lists {
        let _ = write!(
            html,
            "<h2 style=\"left:{left}px;top:{}px;width:{content}px;height:20px\">{}</h2>",
            y + 16.0,
            escape(section.title())
        );
        y += SECTION;
        for def in defs {
            let key = def.key;
            let locked = settings.is_locked(key);
            let text_width = control_left - left - 80.0;
            let _ = write!(
                html,
                "<p style=\"left:{left}px;top:{}px;width:{content}px;height:{ROW}px;\
                 border-top:1px solid {sunken}\"></p>\
                 <p style=\"left:{left}px;top:{}px;width:{text_width}px;height:20px;font-weight:500\">{}</p>\
                 <p style=\"left:{left}px;top:{}px;width:{text_width}px;height:20px;color:{muted};font-size:13px\">{}</p>",
                y,
                y + 14.0,
                escape(def.label),
                y + 36.0,
                escape(&fit(
                    if locked {
                        "Managed by your organization"
                    } else {
                        def.help
                    },
                    text_width
                )),
            );
            let value = settings.get(key).unwrap_or(Value::Bool(false));
            let top = y + (ROW - BUTTON) / 2.0;
            let control_ink = if locked { muted } else { ink };
            match (def.kind, &value) {
                (Kind::Bool, Value::Bool(on)) => {
                    // A switch: accent track when on.
                    let (track, knob_left) = if *on {
                        (if locked { muted } else { accent }, 24.0)
                    } else {
                        (sunken, 4.0)
                    };
                    let x = control_left + CONTROL - 48.0;
                    let _ = write!(
                        html,
                        "<span title=\"{}\" style=\"left:{x}px;top:{}px;width:44px;height:24px;\
                         border-radius:12px;background:{track};border:1px solid {boundary}\"></span>\
                         <span style=\"left:{}px;top:{}px;width:16px;height:16px;border-radius:8px;\
                         background:{raised};border:1px solid {boundary}\"></span>",
                        if *on { "On" } else { "Off" },
                        top + 2.0,
                        x + knob_left,
                        top + 6.0,
                    );
                }
                (Kind::Choice(_), Value::Text(word)) => {
                    stepper(
                        &mut html,
                        (control_left, top),
                        &choice_label(word),
                        locked,
                        [control_ink, sunken, raised],
                    );
                }
                (Kind::Integer { .. }, Value::Integer(n)) => {
                    let shown = if key == "appearance.ui_scale" {
                        format!("{n}%")
                    } else {
                        n.to_string()
                    };
                    stepper(
                        &mut html,
                        (control_left, top),
                        &shown,
                        locked,
                        [control_ink, sunken, raised],
                    );
                }
                (Kind::Text { .. }, _) => {
                    let editing = match &state.field {
                        Field::Text(k, draft) if *k == key => Some(draft.text().to_owned()),
                        _ => None,
                    };
                    let border = if editing.is_some() {
                        format!("2px solid {focus}")
                    } else {
                        format!("1px solid {boundary}")
                    };
                    let text = editing.clone().unwrap_or_else(|| value.to_string());
                    let caret = if editing.is_some() {
                        format!("<b style=\"border-left:2px solid {focus}\">&#8203;</b>")
                    } else {
                        String::new()
                    };
                    let shown = if text.is_empty() && editing.is_none() {
                        format!("<i style=\"font-style:normal;color:{muted}\">Not set</i>")
                    } else {
                        format!("{}{caret}", escape(&fit(&text, CONTROL - 24.0)))
                    };
                    let _ = write!(
                        html,
                        "<span style=\"left:{control_left}px;top:{top}px;width:{CONTROL}px;height:{BUTTON}px;\
                         line-height:{}px;text-align:left;padding-left:10px;color:{control_ink};\
                         background:{raised};border:{border}\">{shown}</span>",
                        BUTTON - 4.0
                    );
                }
                _ => {}
            }
            if let Some((l, t, w, h)) = at(Hit::Reset(key)) {
                let _ = write!(
                    html,
                    "<span style=\"left:{l}px;top:{t}px;width:{w}px;height:{h}px;line-height:{h}px;\
                     color:{accent}\">Reset</span>"
                );
            }
            y += ROW;
            if let Some((_, message)) = state.message.as_ref().filter(|(k, _)| *k == key) {
                let _ = write!(
                    html,
                    "<p style=\"left:{left}px;top:{}px;width:{content}px;height:20px;color:{danger};font-size:13px\">{}</p>",
                    y - 6.0,
                    escape(&fit(message, content))
                );
                y += 20.0;
            }
        }
    }
    html.push_str("</main></body></html>");
    html
}

/// A value between "previous" and "next" buttons (choices and numbers),
/// in `[ink, button, field]` colours.
fn stepper(
    html: &mut String,
    (left, top): (f64, f64),
    shown: &str,
    locked: bool,
    [ink, sunken, raised]: [rustic_harness::tokens::Rgb; 3],
) {
    let buttons = if locked {
        String::new()
    } else {
        format!(
            "<span style=\"left:{left}px;top:{top}px;width:{BUTTON}px;height:{BUTTON}px;\
             line-height:{BUTTON}px;font-size:18px;background:{sunken};color:{ink}\">&#8249;</span>\
             <span style=\"left:{}px;top:{top}px;width:{BUTTON}px;height:{BUTTON}px;\
             line-height:{BUTTON}px;font-size:18px;background:{sunken};color:{ink}\">&#8250;</span>",
            left + CONTROL - BUTTON
        )
    };
    let _ = write!(
        html,
        "<span style=\"left:{}px;top:{top}px;width:{}px;height:{BUTTON}px;line-height:{BUTTON}px;\
         background:{raised};color:{ink}\">{}</span>{buttons}",
        left + BUTTON + 4.0,
        CONTROL - 2.0 * BUTTON - 8.0,
        escape(&fit(shown, CONTROL - 2.0 * BUTTON - 16.0)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn center((l, t, w, h): Rect) -> (f64, f64) {
        (l + w / 2.0, t + h / 2.0)
    }

    fn rect_of(settings: &Settings, state: &PageState, wanted: Hit) -> Rect {
        layout(settings, state, 1000.0)
            .0
            .into_iter()
            .find(|(hit, _)| *hit == wanted)
            .map(|(_, rect)| rect)
            .expect("on the page")
    }

    #[test]
    fn clicks_change_switches_choices_and_numbers_and_reset_returns_them() {
        let mut settings = Settings::new();
        let mut state = PageState::default();
        let (x, y) = center(rect_of(
            &settings,
            &state,
            Hit::Toggle("appearance.bookmarks_bar"),
        ));
        let target = hit(&settings, &state, 1000.0, x, y).expect("a control");
        assert_eq!(
            state.click(&mut settings, target),
            Some("appearance.bookmarks_bar")
        );
        assert_eq!(settings.bool("appearance.bookmarks_bar"), Some(true));
        assert_eq!(
            state.click(&mut settings, Hit::NextChoice("appearance.theme")),
            Some("appearance.theme")
        );
        assert_eq!(settings.text("appearance.theme").as_deref(), Some("light"));
        state.click(&mut settings, Hit::PreviousChoice("appearance.theme"));
        state.click(&mut settings, Hit::PreviousChoice("appearance.theme"));
        assert_eq!(
            settings.text("appearance.theme").as_deref(),
            Some("high-contrast")
        );
        state.click(&mut settings, Hit::Increment("appearance.ui_scale"));
        assert_eq!(settings.integer("appearance.ui_scale"), Some(110));
        // A changed setting offers Reset, which brings the default back.
        let reset = rect_of(&settings, &state, Hit::Reset("appearance.ui_scale"));
        let (x, y) = center(reset);
        let target = hit(&settings, &state, 1000.0, x, y).expect("reset");
        state.click(&mut settings, target);
        assert_eq!(settings.integer("appearance.ui_scale"), Some(100));
        assert!(!settings.is_changed("appearance.ui_scale"));
    }

    #[test]
    fn text_settings_validate_and_say_what_to_do() {
        let mut settings = Settings::new();
        let mut state = PageState::default();
        state.click(&mut settings, Hit::EditText("startup.home_page"));
        assert!(state.editing());
        state.text(" padded ");
        assert_eq!(state.commit(&mut settings), None);
        assert!(
            state
                .message
                .as_ref()
                .is_some_and(|(k, _)| *k == "startup.home_page")
        );
        for _ in 0..10 {
            state.key(EditKey::Backspace);
        }
        state.text("https://example.org/");
        assert_eq!(state.commit(&mut settings), Some("startup.home_page"));
        assert_eq!(
            settings.text("startup.home_page").as_deref(),
            Some("https://example.org/")
        );
        assert!(!state.editing());
    }

    #[test]
    fn managed_settings_have_no_controls_and_say_so() {
        let mut settings = Settings::new();
        settings.apply_policy("rustic-policy 1\nappearance.bookmarks_bar = true\n");
        let state = PageState::default();
        let (hits, _) = layout(&settings, &state, 1000.0);
        assert!(
            !hits
                .iter()
                .any(|(hit, _)| *hit == Hit::Toggle("appearance.bookmarks_bar"))
        );
        let html = document(
            &settings,
            &state,
            1000.0,
            600.0,
            0.0,
            &Theme::get(rustic_harness::tokens::ThemeName::Light),
        );
        assert!(html.contains("Managed by your organization"));
        assert!(html.is_ascii());
    }

    #[test]
    fn search_filters_rows_and_an_empty_result_says_what_to_try() {
        let settings = Settings::new();
        let mut state = PageState::default();
        state.click(&mut Settings::new(), Hit::Search);
        state.text("cookies");
        let (hits, _) = layout(&settings, &state, 1000.0);
        assert!(
            hits.iter()
                .any(|(hit, _)| *hit == Hit::NextChoice("privacy.third_party_cookies"))
        );
        assert!(
            !hits
                .iter()
                .any(|(hit, _)| *hit == Hit::NextChoice("appearance.theme"))
        );
        state.text(" zzzz");
        let html = document(
            &settings,
            &state,
            1000.0,
            600.0,
            0.0,
            &Theme::get(rustic_harness::tokens::ThemeName::Dark),
        );
        assert!(html.contains("No setting matches"));
    }
}
