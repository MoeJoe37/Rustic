//! Multi-window browser session management, moving tabs between windows, and
//! tab group commands (`features.windows`, pays TD-302).

/// Maximum concurrent browser windows in one process.
pub const MAX_WINDOWS: usize = 64;
/// Maximum tab groups per window.
pub const MAX_TAB_GROUPS: usize = 32;

/// Palette colors for tab groups.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TabGroupColor {
    /// Neutral grey.
    Grey,
    /// Blue.
    Blue,
    /// Red.
    Red,
    /// Amber/Yellow.
    Yellow,
    /// Green.
    Green,
    /// Pink.
    Pink,
    /// Purple.
    Purple,
    /// Cyan.
    Cyan,
    /// Rustic orange.
    Orange,
}

/// A named, colored, collapsible tab group inside a browser window.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TabGroup {
    /// Unique group ID.
    pub id: u64,
    /// Group label.
    pub title: String,
    /// Group accent color.
    pub color: TabGroupColor,
    /// Whether the group is collapsed in the tab strip.
    pub collapsed: bool,
}

/// One tab owned by a [`BrowserWindow`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WindowTab {
    /// Unique tab ID across the process.
    pub id: u64,
    /// Current URL.
    pub url: String,
    /// Current display title.
    pub title: String,
    /// Whether the tab is pinned.
    pub pinned: bool,
    /// Optional tab group ID within its owning window.
    pub group_id: Option<u64>,
}

/// One browser window (normal or private) inside a multi-window process.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BrowserWindow {
    /// Unique window ID.
    pub id: u64,
    /// Whether this is an isolated private-browsing window.
    pub private: bool,
    /// Tabs in strip order.
    pub tabs: Vec<WindowTab>,
    /// Index of the active tab in `tabs`.
    pub active_tab: usize,
    /// Tab groups defined in this window.
    pub groups: Vec<TabGroup>,
}

impl BrowserWindow {
    /// The active tab, if any.
    pub fn current_tab(&self) -> Option<&WindowTab> {
        self.tabs.get(self.active_tab)
    }
}

/// Multi-window process manager supporting multiple normal/private windows,
/// moving/detaching tabs across windows (while enforcing private/normal
/// isolation), and full tab group commands.
#[derive(Clone, Debug, Default)]
pub struct WindowManager {
    next_window_id: u64,
    next_tab_id: u64,
    next_group_id: u64,
    windows: Vec<BrowserWindow>,
    focused_window: Option<u64>,
}

impl WindowManager {
    /// Create an empty window manager.
    pub fn new() -> Self {
        Self::default()
    }

    /// All open windows.
    pub fn windows(&self) -> &[BrowserWindow] {
        &self.windows
    }

    /// Currently focused window ID.
    pub fn focused_window_id(&self) -> Option<u64> {
        self.focused_window
    }

    /// Look up a window by ID.
    pub fn get(&self, window_id: u64) -> Option<&BrowserWindow> {
        self.windows.iter().find(|w| w.id == window_id)
    }

    /// Open a new normal or private window with one initial tab.
    pub fn open_window(
        &mut self,
        private: bool,
        initial_url: &str,
        initial_title: &str,
    ) -> Result<(u64, u64), &'static str> {
        if self.windows.len() >= MAX_WINDOWS {
            return Err("maximum number of browser windows reached");
        }
        self.next_window_id = self.next_window_id.saturating_add(1);
        self.next_tab_id = self.next_tab_id.saturating_add(1);
        let win_id = self.next_window_id;
        let tab_id = self.next_tab_id;
        self.windows.push(BrowserWindow {
            id: win_id,
            private,
            tabs: vec![WindowTab {
                id: tab_id,
                url: initial_url.to_owned(),
                title: initial_title.to_owned(),
                pinned: false,
                group_id: None,
            }],
            active_tab: 0,
            groups: Vec::new(),
        });
        self.focused_window = Some(win_id);
        Ok((win_id, tab_id))
    }

    /// Open a new tab inside `window_id`.
    pub fn open_tab(
        &mut self,
        window_id: u64,
        url: &str,
        title: &str,
    ) -> Result<u64, &'static str> {
        let win = self
            .windows
            .iter_mut()
            .find(|w| w.id == window_id)
            .ok_or("unknown window")?;
        self.next_tab_id = self.next_tab_id.saturating_add(1);
        let tab_id = self.next_tab_id;
        win.tabs.push(WindowTab {
            id: tab_id,
            url: url.to_owned(),
            title: title.to_owned(),
            pinned: false,
            group_id: None,
        });
        win.active_tab = win.tabs.len() - 1;
        Ok(tab_id)
    }

    /// Move `tab_id` from `from_window` into `to_window` at `insert_index`.
    /// Refuses cross-privacy moves (normal <-> private). If `from_window`
    /// becomes empty, it is closed automatically.
    pub fn move_tab(
        &mut self,
        from_window: u64,
        tab_id: u64,
        to_window: u64,
        insert_index: usize,
    ) -> Result<(), &'static str> {
        if from_window == to_window {
            let win = self
                .windows
                .iter_mut()
                .find(|w| w.id == from_window)
                .ok_or("unknown window")?;
            let old_idx = win
                .tabs
                .iter()
                .position(|t| t.id == tab_id)
                .ok_or("unknown tab")?;
            let tab = win.tabs.remove(old_idx);
            let target = insert_index.min(win.tabs.len());
            win.tabs.insert(target, tab);
            win.active_tab = target;
            return Ok(());
        }

        let from_idx = self
            .windows
            .iter()
            .position(|w| w.id == from_window)
            .ok_or("unknown source window")?;
        let to_idx = self
            .windows
            .iter()
            .position(|w| w.id == to_window)
            .ok_or("unknown destination window")?;
        if self.windows[from_idx].private != self.windows[to_idx].private {
            return Err("cannot move tabs between normal and private windows");
        }
        let tab_pos = self.windows[from_idx]
            .tabs
            .iter()
            .position(|t| t.id == tab_id)
            .ok_or("unknown tab in source window")?;
        let mut tab = self.windows[from_idx].tabs.remove(tab_pos);
        // Detach from source window's group when moving across windows.
        tab.group_id = None;
        if self.windows[from_idx].tabs.is_empty() {
            let removed_id = self.windows[from_idx].id;
            self.windows.remove(from_idx);
            if self.focused_window == Some(removed_id) {
                self.focused_window = Some(to_window);
            }
        } else if self.windows[from_idx].active_tab >= self.windows[from_idx].tabs.len() {
            self.windows[from_idx].active_tab = self.windows[from_idx].tabs.len() - 1;
        }

        let dest = self
            .windows
            .iter_mut()
            .find(|w| w.id == to_window)
            .expect("destination window exists");
        let pos = insert_index.min(dest.tabs.len());
        dest.tabs.insert(pos, tab);
        dest.active_tab = pos;
        self.focused_window = Some(to_window);
        Ok(())
    }

    /// Detach a tab from an existing window into its own brand-new window of
    /// the same privacy mode.
    pub fn detach_tab_to_new_window(
        &mut self,
        from_window: u64,
        tab_id: u64,
    ) -> Result<u64, &'static str> {
        if self.windows.len() >= MAX_WINDOWS {
            return Err("maximum number of browser windows reached");
        }
        let from_idx = self
            .windows
            .iter()
            .position(|w| w.id == from_window)
            .ok_or("unknown source window")?;
        if self.windows[from_idx].tabs.len() <= 1 {
            return Err("cannot detach the only tab of a window");
        }
        let private = self.windows[from_idx].private;
        let tab_pos = self.windows[from_idx]
            .tabs
            .iter()
            .position(|t| t.id == tab_id)
            .ok_or("unknown tab")?;
        let mut tab = self.windows[from_idx].tabs.remove(tab_pos);
        tab.group_id = None;
        if self.windows[from_idx].active_tab >= self.windows[from_idx].tabs.len() {
            self.windows[from_idx].active_tab = self.windows[from_idx].tabs.len() - 1;
        }
        self.next_window_id = self.next_window_id.saturating_add(1);
        let new_id = self.next_window_id;
        self.windows.push(BrowserWindow {
            id: new_id,
            private,
            tabs: vec![tab],
            active_tab: 0,
            groups: Vec::new(),
        });
        self.focused_window = Some(new_id);
        Ok(new_id)
    }

    /// Create a new tab group in `window_id` and assign `tab_ids` to it.
    pub fn create_tab_group(
        &mut self,
        window_id: u64,
        title: &str,
        color: TabGroupColor,
        tab_ids: &[u64],
    ) -> Result<u64, &'static str> {
        let win = self
            .windows
            .iter_mut()
            .find(|w| w.id == window_id)
            .ok_or("unknown window")?;
        if win.groups.len() >= MAX_TAB_GROUPS {
            return Err("tab group limit reached");
        }
        self.next_group_id = self.next_group_id.saturating_add(1);
        let gid = self.next_group_id;
        win.groups.push(TabGroup {
            id: gid,
            title: title.trim().to_owned(),
            color,
            collapsed: false,
        });
        for tab in &mut win.tabs {
            if tab_ids.contains(&tab.id) {
                tab.group_id = Some(gid);
            }
        }
        Ok(gid)
    }

    /// Rename and/or recolor an existing tab group.
    pub fn update_tab_group(
        &mut self,
        window_id: u64,
        group_id: u64,
        title: Option<&str>,
        color: Option<TabGroupColor>,
    ) -> Result<(), &'static str> {
        let win = self
            .windows
            .iter_mut()
            .find(|w| w.id == window_id)
            .ok_or("unknown window")?;
        let grp = win
            .groups
            .iter_mut()
            .find(|g| g.id == group_id)
            .ok_or("unknown tab group")?;
        if let Some(t) = title {
            grp.title = t.trim().to_owned();
        }
        if let Some(c) = color {
            grp.color = c;
        }
        Ok(())
    }

    /// Toggle a tab group's collapsed state.
    pub fn toggle_group_collapsed(
        &mut self,
        window_id: u64,
        group_id: u64,
    ) -> Result<bool, &'static str> {
        let win = self
            .windows
            .iter_mut()
            .find(|w| w.id == window_id)
            .ok_or("unknown window")?;
        let grp = win
            .groups
            .iter_mut()
            .find(|g| g.id == group_id)
            .ok_or("unknown tab group")?;
        grp.collapsed = !grp.collapsed;
        Ok(grp.collapsed)
    }

    /// Ungroup all tabs in `group_id` and remove the group metadata.
    pub fn ungroup(&mut self, window_id: u64, group_id: u64) -> Result<(), &'static str> {
        let win = self
            .windows
            .iter_mut()
            .find(|w| w.id == window_id)
            .ok_or("unknown window")?;
        for tab in &mut win.tabs {
            if tab.group_id == Some(group_id) {
                tab.group_id = None;
            }
        }
        win.groups.retain(|g| g.id != group_id);
        Ok(())
    }

    /// Close all tabs belonging to `group_id`. If the window has no tabs left,
    /// closes the window.
    pub fn close_tab_group(
        &mut self,
        window_id: u64,
        group_id: u64,
    ) -> Result<usize, &'static str> {
        let idx = self
            .windows
            .iter()
            .position(|w| w.id == window_id)
            .ok_or("unknown window")?;
        let before = self.windows[idx].tabs.len();
        self.windows[idx]
            .tabs
            .retain(|t| t.group_id != Some(group_id));
        self.windows[idx].groups.retain(|g| g.id != group_id);
        let closed = before - self.windows[idx].tabs.len();
        if self.windows[idx].tabs.is_empty() {
            self.windows.remove(idx);
            if self.focused_window == Some(window_id) {
                self.focused_window = self.windows.first().map(|w| w.id);
            }
        } else if self.windows[idx].active_tab >= self.windows[idx].tabs.len() {
            self.windows[idx].active_tab = self.windows[idx].tabs.len() - 1;
        }
        Ok(closed)
    }
}
