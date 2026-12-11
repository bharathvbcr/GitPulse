//! Centralized memory governor for terminal sessions.
//!
//! Coordinates two memory surfaces across `OrchestrationRegistry`, `ScreenFeed`,
//! and `Ring`:
//!
//! 1. **Live `vt100::Parser` budget & LRU eviction**: Plain interactive shells
//!    defer parser creation until a headless `Read`/`Wait` actually inspects
//!    them. When active parsers exceed the global parser-count or byte cap, the
//!    governor selects the coldest unpinned sessions in LRU order for eviction.
//!    Sessions currently pinned by an in-flight `Read` or `Wait` (`pin_count > 0`)
//!    are never evicted.
//! 2. **Tiered buffer sizing**: Focused/active panes keep a 512 KiB `Ring` and
//!    512 KiB `ScreenFeed` backlog; detached or hidden panes shrink to a 64 KiB
//!    `Ring` and 128 KiB `ScreenFeed` backlog via `shrink_to_fit`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

/// Default maximum number of live headless `vt100::Parser` instances kept in RAM.
pub const DEFAULT_MAX_LIVE_PARSERS: usize = 16;

/// Default maximum estimated bytes across all live `vt100::Parser` instances (64 MiB).
pub const DEFAULT_MAX_PARSER_MEMORY_BYTES: usize = 64 * 1024 * 1024;

/// Focused/active pane `Ring` capacity (512 KiB, matching `flow::OUTPUT_WINDOW`).
pub const FOCUSED_RING_BYTES: usize = 512 * 1024;

/// Detached or hidden pane `Ring` capacity (64 KiB).
pub const BACKGROUND_RING_BYTES: usize = 64 * 1024;

/// Focused/active pane `ScreenFeed` backlog cap (512 KiB).
pub const FOCUSED_BACKLOG_BYTES: usize = 512 * 1024;

/// Detached or hidden pane `ScreenFeed` backlog cap (128 KiB).
pub const BACKGROUND_BACKLOG_BYTES: usize = 128 * 1024;

/// Conservative per-cell memory estimate for `vt100::Parser` (cell + attrs + row overhead).
const ESTIMATED_BYTES_PER_VT100_CELL: usize = 48;

/// Buffer sizing tier for a terminal session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BufferTier {
    #[default]
    Focused,
    Background,
}

impl BufferTier {
    /// Target `Ring` capacity in bytes for this tier.
    pub const fn ring_bytes(self) -> usize {
        match self {
            Self::Focused => FOCUSED_RING_BYTES,
            Self::Background => BACKGROUND_RING_BYTES,
        }
    }

    /// Target `ScreenFeed` per-session backlog limit in bytes for this tier.
    pub const fn backlog_bytes(self) -> usize {
        match self {
            Self::Focused => FOCUSED_BACKLOG_BYTES,
            Self::Background => BACKGROUND_BACKLOG_BYTES,
        }
    }
}

/// Estimates heap usage of a `vt100::Parser` for `(rows, cols, scrollback_rows)`.
pub const fn estimate_parser_bytes(rows: u16, cols: u16, scrollback_rows: usize) -> usize {
    let total_rows = (rows as usize).saturating_add(scrollback_rows);
    let cells = total_rows.saturating_mul(cols as usize);
    cells.saturating_mul(ESTIMATED_BYTES_PER_VT100_CELL)
}

#[derive(Debug, Clone)]
struct ParserEntry {
    estimated_bytes: usize,
    last_used_seq: u64,
    tier: BufferTier,
}

#[derive(Debug)]
struct GovernorInner {
    max_live_parsers: usize,
    max_parser_bytes: usize,
    seq: u64,
    live: HashMap<String, ParserEntry>,
    pins: HashMap<String, usize>,
    tiers: HashMap<String, BufferTier>,
    evictions_total: u64,
}

impl GovernorInner {
    fn new(max_live_parsers: usize, max_parser_bytes: usize) -> Self {
        Self {
            max_live_parsers: max_live_parsers.max(1),
            max_parser_bytes: max_parser_bytes.max(1024),
            seq: 0,
            live: HashMap::new(),
            pins: HashMap::new(),
            tiers: HashMap::new(),
            evictions_total: 0,
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.saturating_add(1);
        self.seq
    }

    fn total_bytes(&self) -> usize {
        self.live.values().map(|e| e.estimated_bytes).sum()
    }

    fn is_pinned(&self, session_id: &str) -> bool {
        self.pins.get(session_id).copied().unwrap_or(0) > 0
    }
}

/// Snapshot of governor accounting for telemetry and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GovernorStats {
    pub live_parsers: usize,
    pub estimated_bytes: usize,
    pub pinned_sessions: usize,
    pub evictions_total: u64,
    pub max_live_parsers: usize,
    pub max_parser_bytes: usize,
}

/// RAII guard pinning a session's `vt100::Parser` while a `Read` or `Wait` is in flight.
pub struct ParserPinGuard {
    governor: Arc<MemoryGovernor>,
    session_id: String,
}

impl Drop for ParserPinGuard {
    fn drop(&mut self) {
        self.governor.unpin(&self.session_id);
    }
}

/// Centralized memory governor tracking active `vt100::Parser` budgets and pane tiers.
pub struct MemoryGovernor {
    inner: Mutex<GovernorInner>,
}

impl Default for MemoryGovernor {
    fn default() -> Self {
        Self::from_env()
    }
}

impl MemoryGovernor {
    /// Constructs a governor configured from optional environment overrides:
    /// - `GITPULSE_TERMINAL_MAX_PARSERS`
    /// - `GITPULSE_TERMINAL_MAX_MEMORY_MIB`
    pub fn from_env() -> Self {
        let max_parsers = std::env::var("GITPULSE_TERMINAL_MAX_PARSERS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(DEFAULT_MAX_LIVE_PARSERS);
        let max_bytes = std::env::var("GITPULSE_TERMINAL_MAX_MEMORY_MIB")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&v| v > 0)
            .map(|mib| mib.saturating_mul(1024 * 1024))
            .unwrap_or(DEFAULT_MAX_PARSER_MEMORY_BYTES);
        Self::with_limits(max_parsers, max_bytes)
    }

    /// Constructs a governor with explicit parser count and byte limits.
    pub fn with_limits(max_live_parsers: usize, max_parser_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(GovernorInner::new(max_live_parsers, max_parser_bytes)),
        }
    }

    /// Updates limits dynamically (used by settings/tests). Returns any cold
    /// unpinned session IDs that now exceed the new cap and should be evicted.
    pub fn set_limits(&self, max_live_parsers: usize, max_parser_bytes: usize) -> Vec<String> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.max_live_parsers = max_live_parsers.max(1);
        guard.max_parser_bytes = max_parser_bytes.max(1024);
        Self::select_evictions(&mut guard, None)
    }

    /// Pins `session_id` so its parser cannot be evicted while the returned
    /// guard is alive. Also refreshes its LRU recency.
    pub fn pin(self: &Arc<Self>, session_id: &str) -> ParserPinGuard {
        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let seq = guard.next_seq();
            *guard.pins.entry(session_id.to_owned()).or_insert(0) += 1;
            if let Some(entry) = guard.live.get_mut(session_id) {
                entry.last_used_seq = seq;
            }
        }
        ParserPinGuard {
            governor: Arc::clone(self),
            session_id: session_id.to_owned(),
        }
    }

    fn unpin(&self, session_id: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = guard.pins.get_mut(session_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                guard.pins.remove(session_id);
            }
        }
    }

    /// Marks `session_id` as recently used.
    pub fn touch(&self, session_id: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let seq = guard.next_seq();
        if let Some(entry) = guard.live.get_mut(session_id) {
            entry.last_used_seq = seq;
        }
    }

    /// Updates a session's buffer tier (`Focused` or `Background`).
    pub fn set_tier(&self, session_id: &str, tier: BufferTier) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.tiers.insert(session_id.to_owned(), tier);
        if let Some(entry) = guard.live.get_mut(session_id) {
            entry.tier = tier;
        }
    }

    /// Returns the current buffer tier for `session_id` (`Focused` by default).
    pub fn tier(&self, session_id: &str) -> BufferTier {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard
            .tiers
            .get(session_id)
            .copied()
            .unwrap_or(BufferTier::Focused)
    }

    /// Records that `session_id` now has a live `vt100::Parser` of
    /// `estimated_bytes`, and returns cold unpinned session IDs to evict in
    /// LRU order so the global caps are respected.
    pub fn register_live_parser(&self, session_id: &str, estimated_bytes: usize) -> Vec<String> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let seq = guard.next_seq();
        let tier = guard
            .tiers
            .get(session_id)
            .copied()
            .unwrap_or(BufferTier::Focused);
        guard.live.insert(
            session_id.to_owned(),
            ParserEntry {
                estimated_bytes,
                last_used_seq: seq,
                tier,
            },
        );
        Self::select_evictions(&mut guard, Some(session_id))
    }

    /// Records that `session_id`'s parser has been dropped (evicted or closed).
    pub fn unregister_parser(&self, session_id: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.live.remove(session_id);
    }

    /// Removes all governor metadata when a session is forgotten/closed.
    pub fn forget_session(&self, session_id: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.live.remove(session_id);
        guard.tiers.remove(session_id);
    }

    /// Returns whether `session_id` is currently pinned by an active `Read` or `Wait`.
    pub fn is_pinned(&self, session_id: &str) -> bool {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.is_pinned(session_id)
    }

    /// Returns a point-in-time snapshot of governor counters.
    pub fn stats(&self) -> GovernorStats {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        GovernorStats {
            live_parsers: guard.live.len(),
            estimated_bytes: guard.total_bytes(),
            pinned_sessions: guard.pins.len(),
            evictions_total: guard.evictions_total,
            max_live_parsers: guard.max_live_parsers,
            max_parser_bytes: guard.max_parser_bytes,
        }
    }

    fn select_evictions(guard: &mut GovernorInner, protect: Option<&str>) -> Vec<String> {
        let mut evicted = Vec::new();
        while guard.live.len() > guard.max_live_parsers
            || guard.total_bytes() > guard.max_parser_bytes
        {
            // Prefer evicting Background panes first, then oldest LRU sequence.
            // Never evict the session being registered or any pinned session.
            let victim = guard
                .live
                .iter()
                .filter(|(id, _)| protect != Some(id.as_str()) && !guard.is_pinned(id))
                .min_by_key(|(_, entry)| {
                    let tier_rank = match entry.tier {
                        BufferTier::Background => 0u8,
                        BufferTier::Focused => 1u8,
                    };
                    (tier_rank, entry.last_used_seq)
                })
                .map(|(id, _)| id.clone());
            let Some(victim_id) = victim else {
                break;
            };
            guard.live.remove(&victim_id);
            guard.evictions_total = guard.evictions_total.saturating_add(1);
            evicted.push(victim_id);
        }
        evicted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_cold_unpinned_parsers_in_lru_order_and_respects_pins() {
        let gov = Arc::new(MemoryGovernor::with_limits(2, 64 * 1024 * 1024));
        assert!(gov.register_live_parser("s1", 1024).is_empty());
        assert!(gov.register_live_parser("s2", 1024).is_empty());

        // Pin s1 so it cannot be evicted even though it is the oldest.
        let _pin = gov.pin("s1");
        let evicted = gov.register_live_parser("s3", 1024);
        assert_eq!(evicted, vec!["s2".to_string()]);
        assert_eq!(gov.stats().live_parsers, 2);
        assert_eq!(gov.stats().evictions_total, 1);
    }

    #[test]
    fn evicts_background_before_focused_and_respects_byte_budget() {
        let gov = Arc::new(MemoryGovernor::with_limits(16, 4096));
        gov.set_tier("bg-1", BufferTier::Background);
        gov.set_tier("fg-1", BufferTier::Focused);

        assert!(gov.register_live_parser("fg-1", 2048).is_empty());
        assert!(gov.register_live_parser("bg-1", 2048).is_empty());

        // Adding fg-2 (2048 bytes) pushes total to 6144 > 4096; bg-1 is evicted first.
        let evicted = gov.register_live_parser("fg-2", 2048);
        assert_eq!(evicted, vec!["bg-1".to_string()]);
        assert_eq!(gov.stats().estimated_bytes, 4096);
    }

    #[test]
    fn pin_guard_releases_on_drop() {
        let gov = Arc::new(MemoryGovernor::with_limits(1, 64 * 1024 * 1024));
        gov.register_live_parser("s1", 1024);
        {
            let _pin = gov.pin("s1");
            assert!(gov.is_pinned("s1"));
            // Cannot evict s1 while pinned.
            assert!(gov.register_live_parser("s2", 1024).is_empty());
        }
        assert!(!gov.is_pinned("s1"));
        let evicted = gov.register_live_parser("s3", 1024);
        assert_eq!(evicted.len(), 2);
        assert!(evicted.contains(&"s1".to_string()));
        assert!(evicted.contains(&"s2".to_string()));
    }
}
