//! Per-tab memory accounting and automatic background-tab hibernation policy
//! (`speed.memory`).
//!
//! Keeps total browser memory predictable when dozens of tabs are open by
//! tracking each tab's DOM/JS/image footprint and selecting inactive,
//! unpinned, silent background tabs for hibernation in least-recently-used
//! order whenever memory or live-tab ceilings are exceeded.

/// Configurable memory and live-tab ceilings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MemoryBudgetPolicy {
    /// Soft target per active tab in KiB (default 64 MiB).
    pub per_tab_target_kib: u64,
    /// Total browser memory ceiling in KiB before hibernating background tabs
    /// (default 1024 MiB).
    pub total_budget_kib: u64,
    /// Maximum number of live (non-discarded) tabs kept resident simultaneously.
    pub max_live_tabs: usize,
    /// Minimum idle seconds before an eligible background tab may be discarded.
    pub min_idle_secs: u64,
}

impl Default for MemoryBudgetPolicy {
    fn default() -> Self {
        Self {
            per_tab_target_kib: 64 * 1024,
            total_budget_kib: 1024 * 1024,
            max_live_tabs: 12,
            min_idle_secs: 60,
        }
    }
}

/// Memory and eligibility sample for a single open tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TabMemorySample {
    /// Stable tab identifier.
    pub tab_id: u64,
    /// Resident private memory attributed to this tab's renderer in KiB.
    pub rss_kib: u64,
    /// JavaScript heap bytes in KiB.
    pub js_heap_kib: u64,
    /// Decoded image cache bytes in KiB.
    pub image_cache_kib: u64,
    /// Last monotonic timestamp (seconds) when the tab was foregrounded.
    pub last_active_secs: u64,
    /// Whether this tab is currently focused in any window.
    pub is_active: bool,
    /// Whether this tab is pinned (protected from automatic discard).
    pub is_pinned: bool,
    /// Whether this tab is playing audio (protected from automatic discard).
    pub is_audible: bool,
    /// Whether this tab holds unsaved form input (protected from discard).
    pub has_unsaved_form: bool,
    /// Whether this tab has already been hibernated/discarded.
    pub discarded: bool,
}

impl TabMemorySample {
    /// Whether the tab is eligible to be automatically hibernated at `now_secs`.
    #[must_use]
    pub fn discardable(&self, now_secs: u64, min_idle_secs: u64) -> bool {
        !self.discarded
            && !self.is_active
            && !self.is_pinned
            && !self.is_audible
            && !self.has_unsaved_form
            && now_secs.saturating_sub(self.last_active_secs) >= min_idle_secs
    }
}

/// Reason a tab was selected for hibernation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscardReason {
    /// Live tab count exceeded [`MemoryBudgetPolicy::max_live_tabs`].
    LiveTabCap,
    /// Total browser RSS exceeded [`MemoryBudgetPolicy::total_budget_kib`].
    MemoryPressure,
}

/// Action recommended by [`TabMemoryTracker::plan_discards`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TabDiscardCandidate {
    /// Tab identifier to hibernate.
    pub tab_id: u64,
    /// Estimated KiB reclaimed by hibernating this tab.
    pub reclaimable_kib: u64,
    /// Policy rule that triggered the discard.
    pub reason: DiscardReason,
}

/// Tracks open tab memory footprints and computes bounded hibernation plans.
#[derive(Clone, Debug)]
pub struct TabMemoryTracker {
    /// Active budget policy.
    pub policy: MemoryBudgetPolicy,
    tabs: Vec<TabMemorySample>,
}

impl TabMemoryTracker {
    /// Create a tracker enforcing `policy`.
    #[must_use]
    pub const fn new(policy: MemoryBudgetPolicy) -> Self {
        Self {
            policy,
            tabs: Vec::new(),
        }
    }

    /// Insert or update a tab's memory sample.
    pub fn record(&mut self, sample: TabMemorySample) {
        if let Some(existing) = self.tabs.iter_mut().find(|t| t.tab_id == sample.tab_id) {
            *existing = sample;
        } else {
            self.tabs.push(sample);
        }
    }

    /// Remove a closed tab from tracking.
    pub fn remove(&mut self, tab_id: u64) {
        self.tabs.retain(|t| t.tab_id != tab_id);
    }

    /// Mark `tab_id` as hibernated (reclaiming its renderer footprint down to
    /// minimal metadata).
    pub fn mark_discarded(&mut self, tab_id: u64) -> bool {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.tab_id == tab_id) {
            tab.discarded = true;
            tab.rss_kib = 0;
            tab.js_heap_kib = 0;
            tab.image_cache_kib = 0;
            return true;
        }
        false
    }

    /// Number of currently live (non-discarded) tabs.
    #[must_use]
    pub fn live_tab_count(&self) -> usize {
        self.tabs.iter().filter(|t| !t.discarded).count()
    }

    /// Total RSS across all live tabs in KiB.
    #[must_use]
    pub fn total_rss_kib(&self) -> u64 {
        self.tabs
            .iter()
            .filter(|t| !t.discarded)
            .map(|t| t.rss_kib)
            .sum()
    }

    /// Mean RSS per live tab in KiB (0 when no tabs are live).
    #[must_use]
    pub fn average_rss_per_live_tab_kib(&self) -> u64 {
        let count = self.live_tab_count() as u64;
        self.total_rss_kib().checked_div(count).unwrap_or(0)
    }

    /// Plan which eligible background tabs to hibernate at `now_secs` so both
    /// `max_live_tabs` and `total_budget_kib` are satisfied.
    #[must_use]
    pub fn plan_discards(&self, now_secs: u64) -> Vec<TabDiscardCandidate> {
        let mut live_count = self.live_tab_count();
        let mut total_rss = self.total_rss_kib();
        if live_count <= self.policy.max_live_tabs && total_rss <= self.policy.total_budget_kib {
            return Vec::new();
        }

        let mut eligible: Vec<&TabMemorySample> = self
            .tabs
            .iter()
            .filter(|t| t.discardable(now_secs, self.policy.min_idle_secs))
            .collect();
        // Oldest-used first; break ties by largest RSS first.
        eligible.sort_by(|a, b| {
            a.last_active_secs
                .cmp(&b.last_active_secs)
                .then_with(|| b.rss_kib.cmp(&a.rss_kib))
                .then_with(|| a.tab_id.cmp(&b.tab_id))
        });

        let mut plan = Vec::new();
        for tab in eligible {
            if live_count <= self.policy.max_live_tabs && total_rss <= self.policy.total_budget_kib
            {
                break;
            }
            let reason = if total_rss > self.policy.total_budget_kib {
                DiscardReason::MemoryPressure
            } else {
                DiscardReason::LiveTabCap
            };
            plan.push(TabDiscardCandidate {
                tab_id: tab.tab_id,
                reclaimable_kib: tab.rss_kib,
                reason,
            });
            live_count = live_count.saturating_sub(1);
            total_rss = total_rss.saturating_sub(tab.rss_kib);
        }
        plan
    }
}
