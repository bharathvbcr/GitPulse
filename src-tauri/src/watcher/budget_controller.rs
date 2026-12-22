// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shared priority-tiered watcher budget controller across
//! [`super::WatcherState`], [`super::scan_watch`], and
//! [`super::multiplexer::WorktreeWatchMultiplexer`].
//!
//! Watchers are partitioned into three priority tiers:
//! - Tier 1 ([`WatchTier::ForegroundTab`]): active foreground tab watch.
//! - Tier 2 ([`WatchTier::BackgroundTab`]): open background tab watches.
//! - Tier 3 ([`WatchTier::ScanWatch`]): background scan watches used for
//!   status-cell vouching.
//!
//! Under large repository fleets or tight Linux `inotify` descriptor limits:
//! - Tier 3 keeps a reserved minimum stream floor
//!   ([`DEFAULT_TIER3_SCAN_FLOOR`]) whenever the combined cap is non-zero, and
//!   admits worktrees sharing an already-active multiplexed parent group at
//!   zero extra stream cost.
//! - Tier 1 and Tier 2 registrations may reclaim Linux `inotify` descriptors
//!   from the least-recently-used Tier 3 watchers before degrading to
//!   non-recursive fallback.
//! - Evicted Tier 3 worktrees enter a cooldown window
//!   ([`DEFAULT_EVICTION_COOLDOWN`]) so back-to-back fleet scans do not thrash
//!   `inotify` registrations.

use super::linux_budget::LinuxInotifyBudget;
use crate::supervisor::lock_or_recover;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Minimum number of scan-watch native stream groups reserved for Tier 3
/// background scan watches whenever the combined watch cap is non-zero.
pub(crate) const DEFAULT_TIER3_SCAN_FLOOR: usize = 4;

/// Cooldown window applied to a Tier 3 worktree after it is evicted to reclaim
/// resources, preventing immediate re-registration thrashing during rapid fleet
/// scans.
pub(crate) const DEFAULT_EVICTION_COOLDOWN: Duration = Duration::from_secs(30);

/// Upper bound on tracked eviction-cooldown entries so cooldown memory stays
/// strictly bounded even under sustained fleet churn.
const MAX_COOLDOWN_ENTRIES: usize = 512;

/// Priority tier for a registered filesystem watcher.
///
/// Ordered from lowest (`ScanWatch`) to highest (`ForegroundTab`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub(crate) enum WatchTier {
    /// Tier 3: background scan watch (reclaimable under descriptor pressure).
    ScanWatch = 0,
    /// Tier 2: open background tab watch.
    BackgroundTab = 1,
    /// Tier 1: active foreground tab watch (highest priority).
    ForegroundTab = 2,
}

impl WatchTier {
    pub(crate) const fn as_u8(self) -> u8 {
        self as u8
    }

    pub(crate) const fn from_u8(raw: u8) -> Self {
        match raw {
            2 => Self::ForegroundTab,
            1 => Self::BackgroundTab,
            _ => Self::ScanWatch,
        }
    }

    /// Returns `true` for Tier 1 and Tier 2 tab watches that may reclaim
    /// descriptors from Tier 3 scan watches.
    pub(crate) const fn can_reclaim_tier3(self) -> bool {
        matches!(self, Self::ForegroundTab | Self::BackgroundTab)
    }
}

/// Shared priority-tiered budget controller coordinating tab watches, scan
/// watches, and Linux `inotify` descriptor reclamation.
///
/// Lock order: both internal mutexes (`foreground_key`, `evicted_cooldowns`)
/// are pure leaf locks; neither ever calls into `WatcherState`,
/// `WorktreeWatchMultiplexer`, `MultiplexGroup`, or `CommonDirHub` while held.
pub(crate) struct WatcherBudgetController {
    linux_budget: Arc<LinuxInotifyBudget>,
    tier3_floor: usize,
    eviction_cooldown: Duration,
    foreground_key: Mutex<Option<String>>,
    evicted_cooldowns: Mutex<HashMap<String, Instant>>,
}

impl WatcherBudgetController {
    pub(crate) fn new(linux_budget: Arc<LinuxInotifyBudget>) -> Self {
        Self::with_config(
            linux_budget,
            DEFAULT_TIER3_SCAN_FLOOR,
            DEFAULT_EVICTION_COOLDOWN,
        )
    }

    pub(crate) fn with_config(
        linux_budget: Arc<LinuxInotifyBudget>,
        tier3_floor: usize,
        eviction_cooldown: Duration,
    ) -> Self {
        Self {
            linux_budget,
            tier3_floor,
            eviction_cooldown,
            foreground_key: Mutex::new(None),
            evicted_cooldowns: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn linux_budget(&self) -> &Arc<LinuxInotifyBudget> {
        &self.linux_budget
    }

    #[cfg(test)]
    pub(crate) fn tier3_floor(&self) -> usize {
        self.tier3_floor
    }

    #[cfg(test)]
    pub(crate) fn eviction_cooldown(&self) -> Duration {
        self.eviction_cooldown
    }

    /// Updates which canonical worktree key is currently the Tier 1 foreground
    /// tab.
    #[allow(dead_code)]
    pub(crate) fn set_foreground(&self, key: Option<String>) {
        *lock_or_recover(&self.foreground_key) = key;
    }

    /// Resolves the [`WatchTier`] for a tab registration on `key`.
    ///
    /// If no foreground tab has been explicitly designated yet, or if `key`
    /// matches the current foreground tab, returns [`WatchTier::ForegroundTab`];
    /// otherwise returns [`WatchTier::BackgroundTab`].
    pub(crate) fn tier_for_tab(&self, key: &str) -> WatchTier {
        let fg = lock_or_recover(&self.foreground_key);
        match fg.as_deref() {
            None => WatchTier::ForegroundTab,
            Some(active) if active == key => WatchTier::ForegroundTab,
            Some(_) => WatchTier::BackgroundTab,
        }
    }

    /// Computes the dynamic Tier 3 scan-watch stream-group cap alongside
    /// `active_tab_streams` active tab stream groups under `combined_cap`,
    /// bounded by `max_scan_cap`.
    ///
    /// - When `combined_cap == 0` (explicitly disabled), returns `0`.
    /// - Otherwise guarantees at least `tier3_floor.min(combined_cap)` stream
    ///   groups for Tier 3 scan watches so high tab counts never starve
    ///   background scan vouching to zero.
    pub(crate) fn scan_stream_cap(
        &self,
        active_tab_streams: usize,
        combined_cap: usize,
        max_scan_cap: usize,
    ) -> usize {
        if combined_cap == 0 || max_scan_cap == 0 {
            return 0;
        }
        let floor = self.tier3_floor.min(combined_cap);
        combined_cap
            .saturating_sub(active_tab_streams)
            .max(floor)
            .min(max_scan_cap)
    }

    /// Dynamic admission check for a Tier 3 scan watch on `key`.
    ///
    /// - Denies admission when `combined_cap == 0` or `key` is still inside its
    ///   post-eviction cooldown window.
    /// - Admits at zero extra stream cost when `has_existing_group` is `true`
    ///   (worktree multiplexes onto an already-active parent group).
    /// - Otherwise admits when `scan_only_groups` is strictly below
    ///   [`Self::scan_stream_cap`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn can_admit_scan_watch(
        &self,
        key: &str,
        active_tab_streams: usize,
        scan_only_groups: usize,
        combined_cap: usize,
        max_scan_cap: usize,
        has_existing_group: bool,
        now: Instant,
    ) -> bool {
        if combined_cap == 0 || max_scan_cap == 0 {
            return false;
        }
        if self.is_in_cooldown(key, now) {
            return false;
        }
        if has_existing_group {
            return true;
        }
        let cap = self.scan_stream_cap(active_tab_streams, combined_cap, max_scan_cap);
        scan_only_groups < cap
    }

    /// Records that Tier 3 worktree `key` was evicted at `now`, placing it in
    /// cooldown for [`Self::eviction_cooldown`].
    pub(crate) fn record_eviction(&self, key: &str, now: Instant) {
        if self.eviction_cooldown.is_zero() {
            return;
        }
        let until = now + self.eviction_cooldown;
        let mut map = lock_or_recover(&self.evicted_cooldowns);
        map.retain(|_, expiry| *expiry > now);
        if map.len() >= MAX_COOLDOWN_ENTRIES && !map.contains_key(key) {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, expiry)| **expiry)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
        map.insert(key.to_string(), until);
    }

    /// Clears any active cooldown for `key` (e.g. when promoted to a Tier 1 or
    /// Tier 2 tab watch).
    pub(crate) fn clear_cooldown(&self, key: &str) {
        lock_or_recover(&self.evicted_cooldowns).remove(key);
    }

    /// Returns `true` if `key` is currently within its post-eviction cooldown
    /// window at `now`, lazily pruning an expired entry for `key`.
    pub(crate) fn is_in_cooldown(&self, key: &str, now: Instant) -> bool {
        let mut map = lock_or_recover(&self.evicted_cooldowns);
        match map.get(key) {
            Some(&until) if now < until => true,
            Some(_) => {
                map.remove(key);
                false
            }
            None => false,
        }
    }

    /// Removes all expired cooldown entries at `now`.
    pub(crate) fn prune_expired_cooldowns(&self, now: Instant) {
        lock_or_recover(&self.evicted_cooldowns).retain(|_, expiry| *expiry > now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_tier_ordering_and_roundtrip() {
        assert!(WatchTier::ForegroundTab > WatchTier::BackgroundTab);
        assert!(WatchTier::BackgroundTab > WatchTier::ScanWatch);
        assert!(WatchTier::ForegroundTab.can_reclaim_tier3());
        assert!(WatchTier::BackgroundTab.can_reclaim_tier3());
        assert!(!WatchTier::ScanWatch.can_reclaim_tier3());

        for tier in [
            WatchTier::ScanWatch,
            WatchTier::BackgroundTab,
            WatchTier::ForegroundTab,
        ] {
            assert_eq!(WatchTier::from_u8(tier.as_u8()), tier);
        }
    }

    #[test]
    fn dynamic_admission_preserves_tier3_floor_and_zero_cost_multiplexing() {
        let budget = Arc::new(LinuxInotifyBudget::new(2048));
        let ctrl = WatcherBudgetController::with_config(budget, 4, Duration::from_secs(30));
        let now = Instant::now();

        // Even with 32 active tab streams and combined_cap = 32, Tier 3 keeps
        // its reserved floor of 4 stream groups instead of starving to 0.
        assert_eq!(ctrl.scan_stream_cap(32, 32, 32), 4);
        assert_eq!(ctrl.scan_stream_cap(24, 32, 32), 8);
        assert_eq!(ctrl.scan_stream_cap(0, 96, 32), 32);
        assert_eq!(ctrl.scan_stream_cap(24, 0, 32), 0);

        // New group admitted while scan_only_groups < floor.
        assert!(ctrl.can_admit_scan_watch("/repo-a", 32, 3, 32, 32, false, now));
        // New group denied once scan_only_groups reaches floor.
        assert!(!ctrl.can_admit_scan_watch("/repo-b", 32, 4, 32, 32, false, now));
        // Existing multiplexed parent group is ALWAYS admitted at zero stream cost.
        assert!(ctrl.can_admit_scan_watch("/repo-b", 32, 4, 32, 32, true, now));
        // Explicit disable (combined_cap = 0) blocks even shared groups.
        assert!(!ctrl.can_admit_scan_watch("/repo-b", 0, 0, 0, 32, true, now));
    }

    #[test]
    fn eviction_cooldown_blocks_readmission_until_expiry_and_clears_on_promotion() {
        let budget = Arc::new(LinuxInotifyBudget::new(2048));
        let cooldown = Duration::from_secs(30);
        let ctrl = WatcherBudgetController::with_config(budget, 4, cooldown);
        let t0 = Instant::now();

        ctrl.record_eviction("/wt-evicted", t0);
        assert!(ctrl.is_in_cooldown("/wt-evicted", t0));
        assert!(ctrl.is_in_cooldown("/wt-evicted", t0 + Duration::from_secs(29)));
        assert!(!ctrl.can_admit_scan_watch("/wt-evicted", 0, 0, 32, 32, true, t0));
        assert!(!ctrl.can_admit_scan_watch(
            "/wt-evicted",
            0,
            0,
            32,
            32,
            false,
            t0 + Duration::from_secs(15)
        ));

        // After cooldown expires, re-admission is allowed.
        let after = t0 + cooldown;
        assert!(!ctrl.is_in_cooldown("/wt-evicted", after));
        assert!(ctrl.can_admit_scan_watch("/wt-evicted", 0, 0, 32, 32, false, after));

        // Clearing cooldown (e.g. tab promotion) immediately unblocks.
        ctrl.record_eviction("/wt-promoted", t0);
        assert!(ctrl.is_in_cooldown("/wt-promoted", t0));
        ctrl.clear_cooldown("/wt-promoted");
        assert!(!ctrl.is_in_cooldown("/wt-promoted", t0));
        assert_eq!(ctrl.tier3_floor(), 4);
        assert_eq!(ctrl.eviction_cooldown(), cooldown);

        // Foreground tab designation differentiates Tier 1 vs Tier 2.
        assert_eq!(ctrl.tier_for_tab("/tab-a"), WatchTier::ForegroundTab);
        ctrl.set_foreground(Some("/tab-a".to_string()));
        assert_eq!(ctrl.tier_for_tab("/tab-a"), WatchTier::ForegroundTab);
        assert_eq!(ctrl.tier_for_tab("/tab-b"), WatchTier::BackgroundTab);
    }
}
