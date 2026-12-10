//! Adaptive agent slot capacity, FIFO launch waitlist, and idle-parking promotion.
//!
//! Pairs a memory-profile-derived (or user-configured) agent slot budget with a
//! bounded FIFO waitlist (`MAX_WAITLIST_LEN = 16`, `WAITLIST_EXPIRY = 30 min`).
//!
//! # Dynamic tier scaling
//!
//! Mirrors build-slot leasing (`sysload::lease::capacity`):
//! - [`Tier::Clear`]: full configured slot cap.
//! - [`Tier::Elevated`]: halves available new grants (at least 1).
//! - [`Tier::Severe`]: pauses new grants (0 available) until pressure clears or
//!   a person confirms "Admit anyway".
//!
//! # Promotion & idle parking
//!
//! When an active session finishes, a user parks an idle Waylode-launched
//! session in Health or Task Handoff, or opt-in `auto_park_idle` parks an idle
//! Waylode-launched session, the first waiting launch is promoted with a
//! short-lived reservation token and an `"agent-slot-promoted"` event is
//! emitted so the caller starts immediately.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::activity::{self, IdleReport, SessionActivity};
use super::governor::{GovernorReport, Tier};
use super::profile::ResourceProfile;
use super::{AgentKind, Reading};
use crate::tool_config::{AgentSlotMode, HostLoadSessions};

/// Maximum number of pending launches held in the FIFO waitlist.
pub const MAX_WAITLIST_LEN: usize = 16;

/// Pending waitlist entries expire after 30 minutes.
pub const WAITLIST_EXPIRY: Duration = Duration::from_secs(30 * 60);

/// How long a promoted entry's slot reservation remains valid while the
/// frontend re-invokes launch.
pub const RESERVATION_WINDOW: Duration = Duration::from_secs(60);

/// Event emitted to the frontend when a waitlisted launch is promoted.
pub const AGENT_SLOT_PROMOTED_EVENT: &str = "agent-slot-promoted";

/// Effective slot capacity after scaling by the current governor tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AgentSlotCapacity {
    pub configured: u32,
    pub available: u32,
    pub tier: Tier,
    pub severe_paused: bool,
}

/// Scales the configured agent slot cap by the governor tier.
///
/// - `Tier::Clear` (or an active human override): full `configured` cap.
/// - `Tier::Elevated`: halves available new grants (minimum 1).
/// - `Tier::Severe` (or `!verdict_admit` without override): 0 (pauses new grants).
pub fn effective_agent_slots(
    configured: u32,
    tier: Tier,
    verdict_admit: bool,
    overridden: bool,
) -> AgentSlotCapacity {
    let configured = configured.max(1);
    if overridden {
        return AgentSlotCapacity {
            configured,
            available: configured,
            tier,
            severe_paused: false,
        };
    }
    match tier {
        Tier::Severe => AgentSlotCapacity {
            configured,
            available: 0,
            tier,
            severe_paused: true,
        },
        _ if !verdict_admit => AgentSlotCapacity {
            configured,
            available: 0,
            tier,
            severe_paused: true,
        },
        Tier::Elevated => AgentSlotCapacity {
            configured,
            available: (configured / 2).max(1),
            tier,
            severe_paused: false,
        },
        Tier::Clear => AgentSlotCapacity {
            configured,
            available: configured,
            tier,
            severe_paused: false,
        },
    }
}

/// Request payload when enqueuing a launch onto the backend slot waitlist.
#[derive(Debug, Clone, Deserialize)]
pub struct WaitlistEnqueueRequest {
    pub task_id: Option<String>,
    pub task_title: String,
    pub repo_path: String,
    pub repo_name: String,
    pub provider: String,
    pub reason: Option<String>,
}

/// Internal FIFO waitlist entry.
#[derive(Debug, Clone)]
pub struct WaitlistEntry {
    pub id: String,
    pub task_id: Option<String>,
    pub task_title: String,
    pub repo_path: String,
    pub repo_name: String,
    pub provider: String,
    pub reason: String,
    pub enqueued_at_ms: u64,
    pub enqueued_mono: Instant,
}

/// A promoted entry holding a short reservation window so its immediate
/// re-launch passes `governor::admit` even while the old session finishes exiting.
#[derive(Debug, Clone)]
struct PromotedReservation {
    id: String,
    task_id: Option<String>,
    repo_path: String,
    provider: String,
    expires_at: Instant,
    /// Whether this promotion came from a human "Admit anyway" override.
    overridden: bool,
}

/// Payload emitted via `"agent-slot-promoted"` when a waiter is promoted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PromotedLaunch {
    pub id: String,
    pub task_id: Option<String>,
    pub repo_path: String,
    pub provider: String,
    pub overridden: bool,
}

/// Returned to the caller immediately upon enqueueing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WaitlistTicket {
    pub id: String,
    /// 1-based FIFO position in the waitlist.
    pub position: usize,
    pub total_waiting: usize,
    pub active_sessions: u32,
    pub configured_slots: u32,
    pub available_slots: u32,
    pub reason: String,
}

/// Public view of one waiting entry for Health and Task Handoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WaitlistItem {
    pub id: String,
    pub position: usize,
    pub task_id: Option<String>,
    pub task_title: String,
    pub repo_path: String,
    pub repo_name: String,
    pub provider: String,
    pub waiting_ms: u64,
    pub reason: String,
}

/// One active or idle agent session shown in the Health Agent slots table.
#[derive(Debug, Clone, Serialize)]
pub struct AgentSlotSession {
    pub slot_index: usize,
    pub kind: AgentKind,
    pub pid: i32,
    pub start_us: u64,
    pub cwd: Option<String>,
    pub directory_name: String,
    pub footprint: Reading<u64>,
    pub terminal_session: Option<String>,
    pub launched_by_waylode: bool,
    /// `"active"`, `"idle"`, or `"unknown"`.
    pub state: String,
    pub idle_since_ms: Option<u64>,
    pub parkable: bool,
    pub park_blocked: Option<String>,
}

/// Unified Agent slots status consumed by Health and Task Handoff.
#[derive(Debug, Clone, Serialize)]
pub struct AgentSlotStatus {
    pub mode: AgentSlotMode,
    pub configured_slots: u32,
    pub profile_default_slots: u32,
    pub available_slots: u32,
    pub active_sessions: u32,
    pub tier: Tier,
    pub severe_paused: bool,
    pub auto_park_idle: bool,
    pub waitlist_cap: usize,
    pub waitlist_expiry_s: u64,
    pub total_footprint_bytes: u64,
    pub sessions: Vec<AgentSlotSession>,
    pub parkable_idle: Vec<AgentSlotSession>,
    pub waitlist: Vec<WaitlistItem>,
}

/// Result of `cmd_host_load_waitlist_enqueue`.
#[derive(Debug, Clone, Serialize)]
pub struct WaitlistEnqueueResult {
    pub ticket: WaitlistTicket,
    pub promoted_immediately: bool,
    pub status: AgentSlotStatus,
}

/// Bounded FIFO waitlist + promoted-launch reservations.
#[derive(Debug, Default)]
pub struct SlotWaitlist {
    queue: VecDeque<WaitlistEntry>,
    reservations: Vec<PromotedReservation>,
}

static NEXT_TICKET_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_ticket_id() -> String {
    let seq = NEXT_TICKET_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("wl-{seq}")
}

fn wall_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn normalize_repo_key(path: &str) -> String {
    let trimmed = path.trim().trim_end_matches(['/', '\\']);
    std::fs::canonicalize(trimmed).map_or_else(
        |_| trimmed.to_string(),
        |p| p.to_string_lossy().into_owned(),
    )
}

fn directory_name_of(cwd: Option<&str>) -> String {
    cwd.and_then(|p| Path::new(p).file_name())
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| cwd.unwrap_or("unknown").to_string())
}

impl SlotWaitlist {
    /// Removes waitlist entries older than [`WAITLIST_EXPIRY`] and expired reservations.
    pub fn prune(&mut self, now: Instant) -> usize {
        let before = self.queue.len();
        self.queue
            .retain(|entry| now.saturating_duration_since(entry.enqueued_mono) < WAITLIST_EXPIRY);
        self.reservations.retain(|r| r.expires_at > now);
        before.saturating_sub(self.queue.len())
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Enqueues a launch in FIFO order. Returns `Err` if the waitlist is at
    /// [`MAX_WAITLIST_LEN`] after pruning expired entries.
    pub fn enqueue(
        &mut self,
        now: Instant,
        req: WaitlistEnqueueRequest,
        active_sessions: u32,
        capacity: AgentSlotCapacity,
    ) -> Result<WaitlistTicket, String> {
        self.prune(now);
        // Deduplicate if the exact same task_id is already waiting.
        if let Some(ref task_id) = req.task_id {
            if let Some(pos) = self
                .queue
                .iter()
                .position(|e| e.task_id.as_deref() == Some(task_id.as_str()))
            {
                let entry = &self.queue[pos];
                return Ok(WaitlistTicket {
                    id: entry.id.clone(),
                    position: pos + 1,
                    total_waiting: self.queue.len(),
                    active_sessions,
                    configured_slots: capacity.configured,
                    available_slots: capacity.available,
                    reason: entry.reason.clone(),
                });
            }
        }
        if self.queue.len() >= MAX_WAITLIST_LEN {
            return Err(format!(
                "The agent slot waitlist is full ({MAX_WAITLIST_LEN} pending launches). Cancel a queued launch or park an idle session first."
            ));
        }
        let id = next_ticket_id();
        let reason = req.reason.unwrap_or_else(|| {
            if capacity.severe_paused {
                "Severe host pressure paused new agent launches".to_string()
            } else {
                format!(
                    "All {} agent slot{} are in use",
                    capacity.available,
                    if capacity.available == 1 { "" } else { "s" }
                )
            }
        });
        let entry = WaitlistEntry {
            id: id.clone(),
            task_id: req.task_id,
            task_title: if req.task_title.trim().is_empty() {
                req.repo_name.clone()
            } else {
                req.task_title
            },
            repo_path: req.repo_path,
            repo_name: req.repo_name,
            provider: req.provider,
            reason: reason.clone(),
            enqueued_at_ms: wall_now_ms(),
            enqueued_mono: now,
        };
        self.queue.push_back(entry);
        let position = self.queue.len();
        Ok(WaitlistTicket {
            id,
            position,
            total_waiting: position,
            active_sessions,
            configured_slots: capacity.configured,
            available_slots: capacity.available,
            reason,
        })
    }

    /// Cancels a waiting entry by ticket id.
    pub fn cancel(&mut self, id: &str) -> bool {
        if let Some(pos) = self.queue.iter().position(|e| e.id == id) {
            self.queue.remove(pos);
            true
        } else {
            false
        }
    }

    /// Promotes as many waiting launches from the front of the FIFO queue as
    /// fit into currently free slots. Never promotes while `capacity.severe_paused`
    /// is true.
    pub fn promote_available(
        &mut self,
        now: Instant,
        active_sessions: u32,
        capacity: AgentSlotCapacity,
    ) -> Vec<PromotedLaunch> {
        self.prune(now);
        if capacity.severe_paused || self.queue.is_empty() {
            return Vec::new();
        }
        let in_flight = u32::try_from(self.reservations.len()).unwrap_or(u32::MAX);
        let used = active_sessions.saturating_add(in_flight);
        let free = capacity.available.saturating_sub(used) as usize;
        if free == 0 {
            return Vec::new();
        }
        let mut promoted = Vec::with_capacity(free.min(self.queue.len()));
        for _ in 0..free {
            let Some(entry) = self.queue.pop_front() else {
                break;
            };
            self.reservations.push(PromotedReservation {
                id: entry.id.clone(),
                task_id: entry.task_id.clone(),
                repo_path: normalize_repo_key(&entry.repo_path),
                provider: entry.provider.clone(),
                expires_at: now + RESERVATION_WINDOW,
                overridden: false,
            });
            promoted.push(PromotedLaunch {
                id: entry.id,
                task_id: entry.task_id,
                repo_path: entry.repo_path,
                provider: entry.provider,
                overridden: false,
            });
        }
        promoted
    }

    /// Promotes a specific waiting entry via a human-confirmed "Admit anyway"
    /// override (works even under `Tier::Severe` or when all slots are full).
    pub fn promote_override(&mut self, now: Instant, id: &str) -> Option<PromotedLaunch> {
        self.prune(now);
        let pos = self.queue.iter().position(|e| e.id == id)?;
        let entry = self.queue.remove(pos)?;
        self.reservations.push(PromotedReservation {
            id: entry.id.clone(),
            task_id: entry.task_id.clone(),
            repo_path: normalize_repo_key(&entry.repo_path),
            provider: entry.provider.clone(),
            expires_at: now + RESERVATION_WINDOW,
            overridden: true,
        });
        Some(PromotedLaunch {
            id: entry.id,
            task_id: entry.task_id,
            repo_path: entry.repo_path,
            provider: entry.provider,
            overridden: true,
        })
    }

    /// Checks whether a launch for `repo_path` holds a live promoted
    /// reservation. Does not consume it until expiry so the multiple admission
    /// sites of one launch (`CheckoutProbe`, `EnsureRoom`, `PtySpawn`) all pass.
    pub fn has_reservation(&mut self, now: Instant, repo_path: &str) -> Option<bool> {
        self.prune(now);
        let key = normalize_repo_key(repo_path);
        self.reservations
            .iter()
            .find(|r| r.repo_path == key)
            .map(|r| r.overridden)
    }

    /// Snapshot of waiting items for UI rendering.
    pub fn items(&mut self, now: Instant) -> Vec<WaitlistItem> {
        self.prune(now);
        self.queue
            .iter()
            .enumerate()
            .map(|(idx, e)| WaitlistItem {
                id: e.id.clone(),
                position: idx + 1,
                task_id: e.task_id.clone(),
                task_title: e.task_title.clone(),
                repo_path: e.repo_path.clone(),
                repo_name: e.repo_name.clone(),
                provider: e.provider.clone(),
                waiting_ms: u64::try_from(
                    now.saturating_duration_since(e.enqueued_mono).as_millis(),
                )
                .unwrap_or(u64::MAX),
                reason: e.reason.clone(),
            })
            .collect()
    }
}

/// Process-wide slot waitlist.
static APP_WAITLIST: OnceLock<Mutex<SlotWaitlist>> = OnceLock::new();

pub fn global() -> &'static Mutex<SlotWaitlist> {
    APP_WAITLIST.get_or_init(|| Mutex::new(SlotWaitlist::default()))
}

/// Returns `Some(overridden)` if `repo_path` currently holds a live promoted
/// waitlist reservation.
pub fn has_live_reservation(repo_path: &str) -> Option<bool> {
    global()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .has_reservation(Instant::now(), repo_path)
}

/// Builds the unified [`AgentSlotStatus`] snapshot from the current settings,
/// resource profile, governor report, idle classification report, and waitlist.
pub fn build_status(
    now: Instant,
    settings: &HostLoadSessions,
    profile: &ResourceProfile,
    report: &GovernorReport,
    idle: &IdleReport,
    waitlist: &mut SlotWaitlist,
) -> AgentSlotStatus {
    let profile_default_slots = profile.tier.default_agent_slots();
    let configured_slots = settings.configured_slots(profile_default_slots);
    let capacity = effective_agent_slots(
        configured_slots,
        report.verdict.tier,
        report.verdict.admit,
        report.override_remaining_s.is_some(),
    );

    let mut total_footprint_bytes: u64 = 0;
    let mut sessions = Vec::with_capacity(idle.sessions.len());
    let mut parkable_idle = Vec::new();

    for (idx, s) in idle.sessions.iter().enumerate() {
        if let Reading::Value(bytes) = s.footprint {
            total_footprint_bytes = total_footprint_bytes.saturating_add(bytes);
        }
        let (state, idle_since_ms) = match &s.activity {
            SessionActivity::Idle { since_ms, .. } => ("idle".to_string(), Some(*since_ms)),
            SessionActivity::Busy { .. } => ("active".to_string(), None),
            SessionActivity::Unknown { .. } => ("active".to_string(), None),
        };
        let min_idle_ms = idle.idle_after_s.saturating_mul(1000);
        let parkable = activity::is_auto_park_eligible(s, min_idle_ms);
        let row = AgentSlotSession {
            slot_index: idx + 1,
            kind: s.kind,
            pid: s.pid,
            start_us: s.start_us,
            cwd: s.cwd.clone(),
            directory_name: directory_name_of(s.cwd.as_deref()),
            footprint: s.footprint,
            terminal_session: s.terminal_session.clone(),
            launched_by_waylode: s.terminal_session.is_some(),
            state,
            idle_since_ms,
            parkable,
            park_blocked: s.park_blocked.clone(),
        };
        if parkable {
            parkable_idle.push(row.clone());
        }
        sessions.push(row);
    }

    let active_sessions = u32::try_from(sessions.len()).unwrap_or(u32::MAX);
    let items = waitlist.items(now);

    AgentSlotStatus {
        mode: settings.mode,
        configured_slots,
        profile_default_slots,
        available_slots: capacity.available,
        active_sessions,
        tier: report.verdict.tier,
        severe_paused: capacity.severe_paused,
        auto_park_idle: settings.auto_park_idle,
        waitlist_cap: MAX_WAITLIST_LEN,
        waitlist_expiry_s: WAITLIST_EXPIRY.as_secs(),
        total_footprint_bytes,
        sessions,
        parkable_idle,
        waitlist: items,
    }
}

/// Evaluates the waitlist against live session counts and governor tier,
/// optionally auto-parking an idle Waylode-launched session if `auto_park_idle`
/// is enabled and launches are waiting. Returns any newly promoted launches.
pub fn tick_and_promote(
    terminal_sessions: Option<&crate::terminal::TerminalSessions>,
) -> Vec<PromotedLaunch> {
    let settings = crate::tool_config::host_load_sessions();
    let profile = super::profile();
    let report = super::governor_report();
    let configured = settings.configured_slots(profile.tier.default_agent_slots());
    let capacity = effective_agent_slots(
        configured,
        report.verdict.tier,
        report.verdict.admit,
        report.override_remaining_s.is_some(),
    );

    let now = Instant::now();
    let has_waiters = {
        let mut wl = global()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        wl.prune(now);
        !wl.is_empty()
    };
    if !has_waiters || capacity.severe_paused {
        return Vec::new();
    }

    let active_sessions = super::status()
        .procs
        .filter(|p| p.ok)
        .map_or(0, |p| u32::try_from(p.sessions.len()).unwrap_or(u32::MAX));

    // If all available slots are occupied and the user explicitly opted into
    // auto-parking idle Waylode-launched sessions, park one eligible idle
    // session and assume 1 slot freed immediately so promotion does not lag.
    let mut effective_active = active_sessions;
    if effective_active >= capacity.available && settings.auto_park_idle {
        if let Some(terminals) = terminal_sessions {
            if let Some(Ok(_)) = activity::auto_park_idle_session(terminals) {
                effective_active = effective_active.saturating_sub(1);
            }
        }
    }

    global()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .promote_available(now, effective_active, capacity)
}

/// Immediately promotes the next waiting launch after a manual idle-session
/// park, unless the host is in `Tier::Severe` (without override).
pub fn promote_after_park() -> Vec<PromotedLaunch> {
    let settings = crate::tool_config::host_load_sessions();
    let profile = super::profile();
    let report = super::governor_report();
    let configured = settings.configured_slots(profile.tier.default_agent_slots());
    let capacity = effective_agent_slots(
        configured,
        report.verdict.tier,
        report.verdict.admit,
        report.override_remaining_s.is_some(),
    );
    if capacity.severe_paused {
        return Vec::new();
    }
    let active_sessions = super::status()
        .procs
        .filter(|p| p.ok)
        .map_or(0, |p| u32::try_from(p.sessions.len()).unwrap_or(u32::MAX))
        .saturating_sub(1);

    global()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .promote_available(Instant::now(), active_sessions, capacity)
}

/// Human-confirmed "Admit anyway" for one specific waitlisted entry.
/// Preserves the native confirmation dialog (`confirm`) that page script
/// cannot answer.
pub fn admit_anyway_entry(
    id: &str,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<(String, Option<PromotedLaunch>), String> {
    let entry_summary = {
        let mut wl = global()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        wl.prune(Instant::now());
        wl.queue
            .iter()
            .find(|e| e.id == id)
            .map(|e| (e.task_title.clone(), e.repo_name.clone(), e.reason.clone()))
    };
    let Some((task_title, repo_name, reason)) = entry_summary else {
        return Err("That queued launch is no longer in the waitlist.".to_string());
    };
    let question = format!(
        "Start queued launch \"{task_title}\" in {repo_name} now?\n\nIt is waiting because: {reason}.\n\nAdmit anyway? Starting an agent now may add to machine load."
    );
    if !confirm("Admit queued agent launch anyway?", &question) {
        return Err("Not admitted: launch stays in the waitlist.".to_string());
    }
    // Grant both pressure override (if severe) and one-launch session override
    // so the promoted launch passes governor::admit cleanly.
    let report = super::governor_report();
    if !report.verdict.admit {
        let _ = super::grant_override();
    }
    let _ = super::governor::grant_session_override();
    let promoted = global()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .promote_override(Instant::now(), id);
    Ok((
        format!("Admitted \"{task_title}\" from the waitlist."),
        promoted,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(n: usize) -> WaitlistEnqueueRequest {
        WaitlistEnqueueRequest {
            task_id: Some(format!("task-{n}")),
            task_title: format!("Task {n}"),
            repo_path: format!("/repos/r-{n}"),
            repo_name: format!("r-{n}"),
            provider: "claude".into(),
            reason: None,
        }
    }

    #[test]
    fn effective_slots_scale_with_governor_tier() {
        let clear = effective_agent_slots(4, Tier::Clear, true, false);
        assert_eq!(clear.available, 4);
        assert!(!clear.severe_paused);

        let elevated = effective_agent_slots(4, Tier::Elevated, true, false);
        assert_eq!(elevated.available, 2);
        assert!(!elevated.severe_paused);

        // Odd or 1-slot config floors at 1 under Elevated.
        assert_eq!(
            effective_agent_slots(1, Tier::Elevated, true, false).available,
            1
        );
        assert_eq!(
            effective_agent_slots(3, Tier::Elevated, true, false).available,
            1
        );

        let severe = effective_agent_slots(4, Tier::Severe, false, false);
        assert_eq!(severe.available, 0);
        assert!(severe.severe_paused);

        // Human override lifts severe pause.
        let overridden = effective_agent_slots(4, Tier::Severe, false, true);
        assert_eq!(overridden.available, 4);
        assert!(!overridden.severe_paused);
    }

    #[test]
    fn waitlist_enforces_fifo_cap_16_and_30_minute_expiry() {
        let mut wl = SlotWaitlist::default();
        let t0 = Instant::now();
        let cap = effective_agent_slots(4, Tier::Clear, true, false);

        for i in 1..=MAX_WAITLIST_LEN {
            let ticket = wl.enqueue(t0, req(i), 4, cap).unwrap();
            assert_eq!(ticket.position, i);
        }
        assert!(wl.enqueue(t0, req(17), 4, cap).is_err());

        // After 30 minutes, all entries expire and new ones succeed.
        let t_later = t0 + WAITLIST_EXPIRY + Duration::from_secs(1);
        let ticket = wl.enqueue(t_later, req(17), 4, cap).unwrap();
        assert_eq!(ticket.position, 1);
        assert_eq!(wl.len(), 1);
    }

    #[test]
    fn waitlist_promotes_fifo_when_slot_opens_and_pauses_under_severe() {
        let mut wl = SlotWaitlist::default();
        let t0 = Instant::now();
        let clear = effective_agent_slots(4, Tier::Clear, true, false);
        let severe = effective_agent_slots(4, Tier::Severe, false, false);

        let t1 = wl.enqueue(t0, req(1), 4, clear).unwrap();
        let t2 = wl.enqueue(t0, req(2), 4, clear).unwrap();

        // Full slots -> no promotion.
        assert!(wl.promote_available(t0, 4, clear).is_empty());

        // Severe tier -> no promotion even if active_sessions < 4.
        assert!(wl.promote_available(t0, 1, severe).is_empty());

        // Clear tier and 1 slot frees (3 active of 4) -> promotes #1 only.
        let promoted = wl.promote_available(t0, 3, clear);
        assert_eq!(promoted.len(), 1);
        assert_eq!(promoted[0].id, t1.id);
        assert!(wl.has_reservation(t0, "/repos/r-1").is_some());

        // In-flight reservation counts against capacity so #2 does not double-promote.
        assert!(wl.promote_available(t0, 3, clear).is_empty());

        // Cancel #2 works cleanly.
        assert!(wl.cancel(&t2.id));
        assert!(wl.is_empty());
    }

    #[test]
    fn override_promotes_specific_entry_even_under_severe() {
        let mut wl = SlotWaitlist::default();
        let t0 = Instant::now();
        let severe = effective_agent_slots(4, Tier::Severe, false, false);
        let t1 = wl.enqueue(t0, req(1), 4, severe).unwrap();
        let promoted = wl.promote_override(t0, &t1.id).unwrap();
        assert_eq!(promoted.id, t1.id);
        assert!(promoted.overridden);
        assert_eq!(wl.has_reservation(t0, "/repos/r-1"), Some(true));
    }
}
