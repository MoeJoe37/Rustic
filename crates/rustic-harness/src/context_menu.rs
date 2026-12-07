//! Context menus for links, images, selected text, editable fields, media,
//! and the page (`features.context_menus`).

use crate::spellcheck::Misspelling;

/// Hit-test target information used to build a page context menu.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ContextTarget {
    /// Page URL (if any).
    pub page_url: Option<String>,
    /// Hovered link URL (`<a href>`).
    pub link_url: Option<String>,
    /// Hovered image source URL (`<img src>`).
    pub image_url: Option<String>,
    /// Currently selected non-empty text.
    pub selection_text: Option<String>,
    /// Whether the target is an editable control (`<input>`, `<textarea>`, `contenteditable`).
    pub is_editable: bool,
    /// Misspelled word under the caret/right-click in an editable control.
    pub misspelling: Option<Misspelling>,
    /// Hovered media element state (`<video>` / `<audio>`).
    pub media: Option<ContextMediaState>,
    /// Whether Back navigation is available.
    pub can_go_back: bool,
    /// Whether Forward navigation is available.
    pub can_go_forward: bool,
}

/// Media state attached to a right-clicked `<video>` or `<audio>` element.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContextMediaState {
    /// Whether media is currently playing.
    pub playing: bool,
    /// Whether media is muted.
    pub muted: bool,
    /// Whether media is a video eligible for Picture-in-Picture.
    pub has_video: bool,
}

/// Semantic command triggered by activating a context menu item.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextAction {
    /// Open link in a new tab.
    OpenLinkInNewTab(String),
    /// Open link in a new window.
    OpenLinkInNewWindow(String),
    /// Copy link address to clipboard.
    CopyLinkAddress(String),
    /// Open image in a new tab.
    OpenImageInNewTab(String),
    /// Save image via Save As dialog.
    SaveImageAs(String),
    /// Copy image URL to clipboard.
    CopyImageAddress(String),
    /// Copy selected text to clipboard.
    CopySelection(String),
    /// Search selected text using the default search engine.
    SearchSelection(String),
    /// Cut selected text in an editable field.
    Cut,
    /// Paste clipboard text into an editable field.
    Paste,
    /// Select all text in the editable field or page.
    SelectAll,
    /// Replace misspelled word with suggested correction.
    ReplaceMisspelling(String),
    /// Add misspelled word to user's personal spellcheck dictionary.
    AddWordToDictionary(String),
    /// Toggle play/pause on the hovered media element.
    MediaPlayPause,
    /// Toggle mute on the hovered media element.
    MediaToggleMute,
    /// Toggle Picture-in-Picture on the hovered video element.
    MediaTogglePip,
    /// Navigate back.
    Back,
    /// Navigate forward.
    Forward,
    /// Reload page.
    Reload,
    /// Save page via Save As dialog.
    SavePageAs,
    /// Print page.
    PrintPage,
    /// Open view-source for the page.
    ViewSource,
    /// Open Developer Tools inspecting the clicked element.
    InspectElement,
}

/// One entry in a built context menu.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextMenuEntry {
    /// Visual separator between command groups.
    Separator,
    /// Actionable menu item.
    Item {
        /// Accessible menu label.
        label: String,
        /// Whether the item is enabled.
        enabled: bool,
        /// Command to dispatch when activated.
        action: ContextAction,
    },
}

/// A constructed context menu with keyboard selection support.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ContextMenu {
    /// Menu entries in top-to-bottom order.
    pub entries: Vec<ContextMenuEntry>,
}

impl ContextMenu {
    /// All actionable items (excluding separators).
    pub fn actions(&self) -> Vec<&ContextAction> {
        self.entries
            .iter()
            .filter_map(|e| match e {
                ContextMenuEntry::Item { action, .. } => Some(action),
                ContextMenuEntry::Separator => None,
            })
            .collect()
    }

    fn push_item(&mut self, label: impl Into<String>, enabled: bool, action: ContextAction) {
        self.entries.push(ContextMenuEntry::Item {
            label: label.into(),
            enabled,
            action,
        });
    }

    fn push_separator(&mut self) {
        if !self.entries.is_empty()
            && !matches!(self.entries.last(), Some(ContextMenuEntry::Separator))
        {
            self.entries.push(ContextMenuEntry::Separator);
        }
    }
}

/// Build the context menu for `target`, adapting entries to links, images,
/// selections, editable fields (with spellcheck suggestions), media, and page
/// navigation.
pub fn build_context_menu(target: &ContextTarget) -> ContextMenu {
    let mut menu = ContextMenu::default();

    if let Some(misspelling) = &target.misspelling {
        if target.is_editable {
            for suggestion in &misspelling.suggestions {
                menu.push_item(
                    suggestion.clone(),
                    true,
                    ContextAction::ReplaceMisspelling(suggestion.clone()),
                );
            }
            menu.push_item(
                format!("Add \"{}\" to dictionary", misspelling.word),
                true,
                ContextAction::AddWordToDictionary(misspelling.word.clone()),
            );
            menu.push_separator();
        }
    }

    if let Some(link) = &target.link_url {
        menu.push_item(
            "Open link in new tab",
            true,
            ContextAction::OpenLinkInNewTab(link.clone()),
        );
        menu.push_item(
            "Open link in new window",
            true,
            ContextAction::OpenLinkInNewWindow(link.clone()),
        );
        menu.push_item(
            "Copy link address",
            true,
            ContextAction::CopyLinkAddress(link.clone()),
        );
        menu.push_separator();
    }

    if let Some(img) = &target.image_url {
        menu.push_item(
            "Open image in new tab",
            true,
            ContextAction::OpenImageInNewTab(img.clone()),
        );
        menu.push_item(
            "Save image as…",
            true,
            ContextAction::SaveImageAs(img.clone()),
        );
        menu.push_item(
            "Copy image address",
            true,
            ContextAction::CopyImageAddress(img.clone()),
        );
        menu.push_separator();
    }

    if let Some(media) = target.media {
        menu.push_item(
            if media.playing { "Pause" } else { "Play" },
            true,
            ContextAction::MediaPlayPause,
        );
        menu.push_item(
            if media.muted { "Unmute" } else { "Mute" },
            true,
            ContextAction::MediaToggleMute,
        );
        if media.has_video {
            menu.push_item("Picture-in-Picture", true, ContextAction::MediaTogglePip);
        }
        menu.push_separator();
    }

    if target.is_editable {
        let has_sel = target
            .selection_text
            .as_deref()
            .is_some_and(|s| !s.is_empty());
        menu.push_item("Cut", has_sel, ContextAction::Cut);
        menu.push_item(
            "Copy",
            has_sel,
            ContextAction::CopySelection(target.selection_text.clone().unwrap_or_default()),
        );
        menu.push_item("Paste", true, ContextAction::Paste);
        menu.push_item("Select all", true, ContextAction::SelectAll);
        menu.push_separator();
    } else if let Some(sel) = target
        .selection_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        menu.push_item("Copy", true, ContextAction::CopySelection(sel.to_owned()));
        let preview: String = sel.chars().take(32).collect();
        menu.push_item(
            format!("Search for \"{preview}\""),
            true,
            ContextAction::SearchSelection(sel.to_owned()),
        );
        menu.push_separator();
    }

    // Standard page commands when clicking page background (or always include navigation/inspect).
    if target.link_url.is_none()
        && target.image_url.is_none()
        && !target.is_editable
        && target.media.is_none()
    {
        menu.push_item("Back", target.can_go_back, ContextAction::Back);
        menu.push_item("Forward", target.can_go_forward, ContextAction::Forward);
        menu.push_item("Reload", true, ContextAction::Reload);
        menu.push_separator();
        menu.push_item("Save page as…", true, ContextAction::SavePageAs);
        menu.push_item("Print…", true, ContextAction::PrintPage);
        menu.push_item("View page source", true, ContextAction::ViewSource);
        menu.push_separator();
    }

    menu.push_item("Inspect element", true, ContextAction::InspectElement);
    menu
}
