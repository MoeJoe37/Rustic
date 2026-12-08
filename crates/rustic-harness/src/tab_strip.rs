//! Tab strip drag reordering, horizontal overflow scrolling and rich hover
//! cards (`ui.tabs`).

/// Snapshot of one tab shown in the tab strip.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TabSlot {
    /// Stable tab identifier.
    pub id: u64,
    /// Display title.
    pub title: String,
    /// Committed ASCII host (or internal page label).
    pub host: String,
    /// Whether the tab is pinned to the leading edge.
    pub pinned: bool,
    /// Whether the tab is currently playing audio.
    pub audible: bool,
    /// Whether the tab's audio is muted.
    pub muted: bool,
    /// Optional tab group name.
    pub group_label: Option<String>,
    /// Optional approximate renderer memory footprint in KiB.
    pub memory_kib: Option<u64>,
}

/// Active tab drag-reordering state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TabDragState {
    /// Tab id being dragged.
    pub tab_id: u64,
    /// Original index in the tab strip.
    pub origin_index: usize,
    /// Current tentative target index.
    pub target_index: usize,
    /// Pointer X at drag start.
    pub start_x: f64,
    /// Pointer Y at drag start.
    pub start_y: f64,
    /// Current pointer X.
    pub current_x: f64,
    /// Current pointer Y.
    pub current_y: f64,
    /// Whether pointer moved past the drag threshold (`8.0` px).
    pub dragging: bool,
    /// Whether pointer moved vertically far enough (`48.0` px) to detach into
    /// a new window.
    pub detach_requested: bool,
}

impl TabDragState {
    /// Begin tracking a pointer press on tab `tab_id` at `origin_index`.
    #[must_use]
    pub const fn begin(tab_id: u64, origin_index: usize, x: f64, y: f64) -> Self {
        Self {
            tab_id,
            origin_index,
            target_index: origin_index,
            start_x: x,
            start_y: y,
            current_x: x,
            current_y: y,
            dragging: false,
            detach_requested: false,
        }
    }

    /// Update pointer position and compute the constrained drop slot, keeping
    /// pinned tabs within the pinned prefix and unpinned tabs after it.
    pub fn update(&mut self, x: f64, y: f64, tabs: &[TabSlot], tab_width: f64) {
        self.current_x = x;
        self.current_y = y;
        let dx = x - self.start_x;
        let dy = y - self.start_y;
        if !self.dragging && dx.hypot(dy) >= 8.0 {
            self.dragging = true;
        }
        if !self.dragging || tabs.is_empty() {
            return;
        }
        self.detach_requested = dy.abs() >= 48.0;
        let width = tab_width.max(32.0);
        let shift = (dx / width).round() as isize;
        let pinned_count = tabs.iter().filter(|t| t.pinned).count();
        let is_pinned = tabs.get(self.origin_index).is_some_and(|t| t.pinned);
        let (min_idx, max_idx) = if is_pinned {
            (0usize, pinned_count.saturating_sub(1))
        } else {
            (pinned_count, tabs.len().saturating_sub(1))
        };
        let raw = self.origin_index as isize + shift;
        self.target_index = raw.clamp(min_idx as isize, max_idx as isize) as usize;
    }

    /// Commit the drag reorder directly to `tabs` and return the final index.
    pub fn commit(&self, tabs: &mut Vec<TabSlot>) -> Option<usize> {
        if !self.dragging || self.origin_index >= tabs.len() || self.target_index >= tabs.len() {
            return None;
        }
        if self.origin_index == self.target_index {
            return Some(self.origin_index);
        }
        let item = tabs.remove(self.origin_index);
        tabs.insert(self.target_index, item);
        Some(self.target_index)
    }
}

/// Horizontal overflow scroll controller when many tabs exceed the strip width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TabOverflowController {
    /// Available tab strip viewport width in CSS pixels.
    pub viewport_width: f64,
    /// Minimum width of an unpinned tab before overflow activates.
    pub min_tab_width: f64,
    /// Maximum width of an unpinned tab.
    pub max_tab_width: f64,
    /// Width of a pinned tab.
    pub pinned_tab_width: f64,
    /// Current horizontal scroll offset in CSS pixels.
    pub scroll_x: f64,
}

impl Default for TabOverflowController {
    fn default() -> Self {
        Self {
            viewport_width: 800.0,
            min_tab_width: 112.0,
            max_tab_width: 240.0,
            pinned_tab_width: 40.0,
            scroll_x: 0.0,
        }
    }
}

impl TabOverflowController {
    /// Compute `(unpinned_tab_width, total_content_width)` for `tabs`.
    #[must_use]
    pub fn measure(&self, tabs: &[TabSlot]) -> (f64, f64) {
        let pinned = tabs.iter().filter(|t| t.pinned).count();
        let unpinned = tabs.len().saturating_sub(pinned);
        let pinned_w = pinned as f64 * self.pinned_tab_width;
        if unpinned == 0 {
            return (self.max_tab_width, pinned_w);
        }
        let remaining = (self.viewport_width - pinned_w).max(0.0);
        let ideal = (remaining / unpinned as f64).clamp(self.min_tab_width, self.max_tab_width);
        let total = pinned_w + unpinned as f64 * ideal;
        (ideal, total)
    }

    /// Maximum horizontal scroll offset for `tabs`.
    #[must_use]
    pub fn max_scroll(&self, tabs: &[TabSlot]) -> f64 {
        let (_, total) = self.measure(tabs);
        (total - self.viewport_width).max(0.0)
    }

    /// Whether tabs overflow the viewport width.
    #[must_use]
    pub fn is_overflowing(&self, tabs: &[TabSlot]) -> bool {
        self.max_scroll(tabs) > 0.5
    }

    /// Whether scrolling left is possible.
    #[must_use]
    pub fn can_scroll_left(&self) -> bool {
        self.scroll_x > 0.5
    }

    /// Whether scrolling right is possible.
    #[must_use]
    pub fn can_scroll_right(&self, tabs: &[TabSlot]) -> bool {
        self.scroll_x + 0.5 < self.max_scroll(tabs)
    }

    /// Scroll the tab strip horizontally by `delta` CSS pixels, clamped.
    pub fn scroll_by(&mut self, delta: f64, tabs: &[TabSlot]) {
        let max = self.max_scroll(tabs);
        self.scroll_x = (self.scroll_x + delta).clamp(0.0, max);
    }

    /// Ensure tab `index` is fully visible inside the strip viewport.
    pub fn ensure_visible(&mut self, index: usize, tabs: &[TabSlot]) {
        if index >= tabs.len() {
            return;
        }
        let (unpinned_w, _) = self.measure(tabs);
        let mut left = 0.0;
        for tab in &tabs[..index] {
            left += if tab.pinned {
                self.pinned_tab_width
            } else {
                unpinned_w
            };
        }
        let w = if tabs[index].pinned {
            self.pinned_tab_width
        } else {
            unpinned_w
        };
        let right = left + w;
        if left < self.scroll_x {
            self.scroll_x = left;
        } else if right > self.scroll_x + self.viewport_width {
            self.scroll_x = (right - self.viewport_width).max(0.0);
        }
        self.scroll_x = self.scroll_x.clamp(0.0, self.max_scroll(tabs));
    }
}

/// Preview card shown when hovering over a tab in the strip.
#[derive(Clone, Debug, PartialEq)]
pub struct TabHoverCard {
    /// Target tab id.
    pub tab_id: u64,
    /// Full tab title.
    pub title: String,
    /// Host or internal page label.
    pub host: String,
    /// Formatted memory badge (for example, `"48.5 MB"`), when available.
    pub memory_label: Option<String>,
    /// Status badges (`"Pinned"`, `"Playing audio"`, `"Muted"`, group name).
    pub badges: Vec<String>,
    /// Clamped X anchor in window CSS pixels.
    pub anchor_x: f64,
    /// Card width in CSS pixels.
    pub card_width: f64,
}

impl TabHoverCard {
    /// Build a hover card for `tab` clamped inside a window of `window_width`.
    #[must_use]
    pub fn build(tab: &TabSlot, tab_left_x: f64, window_width: f64) -> Self {
        let card_width = 260.0_f64.min((window_width - 16.0).max(120.0));
        let max_x = (window_width - card_width - 8.0).max(8.0);
        let anchor_x = tab_left_x.clamp(8.0, max_x);
        let memory_label = tab.memory_kib.map(format_memory_kib);
        let mut badges = Vec::new();
        if tab.pinned {
            badges.push("Pinned".to_owned());
        }
        if tab.muted {
            badges.push("Muted".to_owned());
        } else if tab.audible {
            badges.push("Playing audio".to_owned());
        }
        if let Some(group) = &tab.group_label {
            badges.push(group.clone());
        }
        Self {
            tab_id: tab.id,
            title: tab.title.clone(),
            host: tab.host.clone(),
            memory_label,
            badges,
            anchor_x,
            card_width,
        }
    }
}

fn format_memory_kib(kib: u64) -> String {
    if kib >= 1_024 * 1_024 {
        format!("{:.1} GB", kib as f64 / (1024.0 * 1024.0))
    } else if kib >= 1_024 {
        format!("{:.1} MB", kib as f64 / 1024.0)
    } else {
        format!("{kib} KB")
    }
}
