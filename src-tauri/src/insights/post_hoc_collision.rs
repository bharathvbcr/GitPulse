//! Post-hoc collision detector for ungated agent sessions.
//!
//! Providers that cannot run `PreToolUse` gating (such as Antigravity IDE
//! `<= 2.32.1` / `agy` CLI 1.x per [`crate::workbench::agy_plugin::PRE_TOOL_USE_UNLOCK_GATE`],
//! or generic terminal/editor agents observed via `fs_observer`) record their
//! edits after the fact. This module compares recent edits across active
//! sessions within a bounded sliding window and emits non-blocking collision
//! warnings whenever two distinct sessions edit the same file and at least one
//! session is ungated.
//!
//! All state is strictly local and bounded; no remote services or plain-Git
//! repository modifications are ever performed.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::ledger::{self, ActorKind, Draft, EventStamp, Outcome};
use crate::workbench::agy_plugin::{parse_agy_semver, PRE_TOOL_USE_BROKEN_MAX_VERSION};

/// Sliding window for comparing recent edits across sessions (5 minutes).
pub const COLLISION_WINDOW_MS: u64 = 5 * 60 * 1000;
/// Cooldown before repeating the same `(repo, path, session_pair)` alert (30s).
pub const ALERT_COOLDOWN_MS: u64 = 30 * 1000;
/// Maximum `(repo_root, rel_path)` keys tracked simultaneously.
const MAX_TRACKED_PATHS: usize = 512;
/// Maximum recent edits retained per tracked path.
const MAX_EDITS_PER_PATH: usize = 16;
/// Maximum post-hoc collision alerts retained in the bounded ring buffer.
const MAX_STORED_ALERTS: usize = 128;

/// One observed file edit fed into the post-hoc collision detector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedEdit {
    pub repo_root: String,
    pub rel_path: String,
    pub session_id: String,
    pub provider: String,
    pub worktree: String,
    pub ungated: bool,
    pub observed_at_ms: u64,
}

/// Non-blocking post-hoc collision warning surfaced in `SessionRow`, ledger,
/// and desktop alerts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostHocCollisionAlert {
    pub repo_root: String,
    pub rel_path: String,
    pub detected_at_ms: u64,
    pub session_a: String,
    pub provider_a: String,
    pub worktree_a: String,
    pub ungated_a: bool,
    pub session_b: String,
    pub provider_b: String,
    pub worktree_b: String,
    pub ungated_b: bool,
    /// Always `true`: post-hoc collision alerts are strictly non-blocking.
    pub advisory: bool,
}

/// Returns whether an Antigravity version string is ungated under
/// [`PRE_TOOL_USE_BROKEN_MAX_VERSION`].
pub fn is_antigravity_ungated(version: Option<&str>) -> bool {
    let Some(raw) = version.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    match parse_agy_semver(raw) {
        Some((maj, min, pat)) if maj >= 2 => (maj, min, pat) <= PRE_TOOL_USE_BROKEN_MAX_VERSION,
        // `agy` CLI 1.x or unparseable version stays ungated per PRE_TOOL_USE_UNLOCK_GATE.
        _ => true,
    }
}

/// Bounded in-memory post-hoc collision detector.
#[derive(Debug, Default)]
pub struct PostHocCollisionDetector {
    edits: HashMap<(String, String), VecDeque<ObservedEdit>>,
    cooldowns: HashMap<(String, String, String, String), u64>,
    alerts: VecDeque<PostHocCollisionAlert>,
}

impl PostHocCollisionDetector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records an edit and returns any new non-blocking collision alerts
    /// triggered against other active sessions editing the same file.
    pub fn record_edit(&mut self, edit: ObservedEdit) -> Vec<PostHocCollisionAlert> {
        let rel = normalize_rel_path(&edit.rel_path);
        if edit.repo_root.is_empty() || rel.is_empty() || edit.session_id.is_empty() {
            return Vec::new();
        }
        let edit = ObservedEdit {
            rel_path: rel.clone(),
            ..edit
        };
        let key = (edit.repo_root.clone(), rel);
        let cutoff = edit.observed_at_ms.saturating_sub(COLLISION_WINDOW_MS);

        if !self.edits.contains_key(&key) && self.edits.len() >= MAX_TRACKED_PATHS {
            self.evict_oldest_path();
        }

        let bucket = self.edits.entry(key.clone()).or_default();
        while bucket
            .front()
            .is_some_and(|old| old.observed_at_ms < cutoff)
        {
            bucket.pop_front();
        }

        let mut emitted = Vec::new();
        for prior in bucket.iter() {
            if prior.session_id == edit.session_id {
                continue;
            }
            if !edit.ungated && !prior.ungated {
                continue;
            }
            let (s1, s2) = if prior.session_id < edit.session_id {
                (prior.session_id.clone(), edit.session_id.clone())
            } else {
                (edit.session_id.clone(), prior.session_id.clone())
            };
            let cooldown_key = (key.0.clone(), key.1.clone(), s1, s2);
            if self
                .cooldowns
                .get(&cooldown_key)
                .is_some_and(|last| edit.observed_at_ms.saturating_sub(*last) < ALERT_COOLDOWN_MS)
            {
                continue;
            }
            self.cooldowns.insert(cooldown_key, edit.observed_at_ms);

            let alert = PostHocCollisionAlert {
                repo_root: edit.repo_root.clone(),
                rel_path: edit.rel_path.clone(),
                detected_at_ms: edit.observed_at_ms,
                session_a: prior.session_id.clone(),
                provider_a: prior.provider.clone(),
                worktree_a: prior.worktree.clone(),
                ungated_a: prior.ungated,
                session_b: edit.session_id.clone(),
                provider_b: edit.provider.clone(),
                worktree_b: edit.worktree.clone(),
                ungated_b: edit.ungated,
                advisory: true,
            };
            if self.alerts.len() >= MAX_STORED_ALERTS {
                self.alerts.pop_front();
            }
            self.alerts.push_back(alert.clone());
            emitted.push(alert);
        }

        // Update or append the current session's latest edit timestamp.
        if let Some(pos) = bucket
            .iter()
            .position(|existing| existing.session_id == edit.session_id)
        {
            bucket.remove(pos);
        }
        if bucket.len() >= MAX_EDITS_PER_PATH {
            bucket.pop_front();
        }
        bucket.push_back(edit);

        emitted
    }

    /// Returns recent non-blocking collision alerts involving `session_id` or
    /// `worktree` within [`COLLISION_WINDOW_MS`] of `now_ms`.
    pub fn alerts_for_session(
        &self,
        session_id: Option<&str>,
        worktree: &str,
        now_ms: u64,
    ) -> Vec<PostHocCollisionAlert> {
        let cutoff = now_ms.saturating_sub(COLLISION_WINDOW_MS);
        self.alerts
            .iter()
            .filter(|a| a.detected_at_ms >= cutoff)
            .filter(|a| {
                session_id.is_some_and(|sid| a.session_a == sid || a.session_b == sid)
                    || (!worktree.is_empty()
                        && (a.worktree_a == worktree || a.worktree_b == worktree))
            })
            .cloned()
            .collect()
    }

    /// Returns all active collision alerts within [`COLLISION_WINDOW_MS`] of `now_ms`.
    pub fn active_alerts(&self, now_ms: u64) -> Vec<PostHocCollisionAlert> {
        let cutoff = now_ms.saturating_sub(COLLISION_WINDOW_MS);
        self.alerts
            .iter()
            .filter(|a| a.detected_at_ms >= cutoff)
            .cloned()
            .collect()
    }

    fn evict_oldest_path(&mut self) {
        if let Some(oldest_key) = self
            .edits
            .iter()
            .min_by_key(|(_, q)| q.back().map_or(0, |e| e.observed_at_ms))
            .map(|(k, _)| k.clone())
        {
            self.edits.remove(&oldest_key);
        }
    }
}

fn global_detector() -> &'static Mutex<PostHocCollisionDetector> {
    static DETECTOR: OnceLock<Mutex<PostHocCollisionDetector>> = OnceLock::new();
    DETECTOR.get_or_init(|| Mutex::new(PostHocCollisionDetector::new()))
}

/// Records an observed edit in the global post-hoc collision detector.
/// Any newly detected collisions are recorded in the repo ledger (if
/// initialized) and offered as non-blocking desktop notices.
pub fn record_global_edit(edit: ObservedEdit) -> Vec<PostHocCollisionAlert> {
    let alerts = {
        let mut guard = global_detector()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.record_edit(edit)
    };
    for alert in &alerts {
        record_alert_to_ledger(alert);
        emit_non_blocking_notice(alert);
    }
    alerts
}

/// Queries active post-hoc collision alerts for a session or worktree.
pub fn global_alerts_for_session(
    session_id: Option<&str>,
    worktree: &str,
    now_ms: u64,
) -> Vec<PostHocCollisionAlert> {
    let guard = global_detector()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.alerts_for_session(session_id, worktree, now_ms)
}

fn record_alert_to_ledger(alert: &PostHocCollisionAlert) {
    if !ledger::is_initialised(&alert.repo_root) {
        return;
    }
    let detail = serde_json::json!({
        "source": "post_hoc_collision",
        "advisory": true,
        "rel_path": alert.rel_path,
        "session_a": alert.session_a,
        "provider_a": alert.provider_a,
        "worktree_a": alert.worktree_a,
        "ungated_a": alert.ungated_a,
        "session_b": alert.session_b,
        "provider_b": alert.provider_b,
        "worktree_b": alert.worktree_b,
        "ungated_b": alert.ungated_b,
    });
    let _ = ledger::append(Draft {
        repo_path: alert.repo_root.clone(),
        worktree_path: (alert.repo_root != alert.worktree_b).then(|| alert.worktree_b.clone()),
        action: "collision.post_hoc".to_string(),
        object: Some(alert.rel_path.clone()),
        session_id: Some(alert.session_b.clone()),
        actor_kind: Some(ActorKind::System),
        actor_id: Some("post-hoc-collision".to_string()),
        outcome: Some(Outcome::Ok),
        detail_json: Some(detail.to_string()),
        event_stamp: Some(EventStamp {
            occurred_at: ledger::ids::iso8601_utc(alert.detected_at_ms),
            occurred_at_basis: "fs".to_string(),
            task_basis: "unbound".to_string(),
        }),
        ..Default::default()
    });
}

fn emit_non_blocking_notice(alert: &PostHocCollisionAlert) {
    let detail = format!(
        "Parallel edit conflict on {}: {} ({}) and {} ({})",
        alert.rel_path, alert.provider_a, alert.session_a, alert.provider_b, alert.session_b
    );
    crate::alerts::offer(crate::alerts::Notice {
        key: format!("collision:{}:{}", alert.repo_root, alert.rel_path),
        origin: crate::alerts::Origin::Hook,
        label: "Collision Warning".to_string(),
        place: Some(alert.rel_path.clone()),
        event: Some("error"),
        detail: Some(detail),
        is_agent: true,
        channel: "post_hoc_collision",
        subject: Some(alert.rel_path.clone()),
        subagent: false,
        agent_id: None,
        fully_idle: None,
        provider_session_id: Some(alert.session_b.clone()),
    });
}

fn normalize_rel_path(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ungated_antigravity_and_codex_editing_same_file_triggers_advisory_alert() {
        assert!(is_antigravity_ungated(Some("2.32.1")));
        assert!(is_antigravity_ungated(Some("1.5.17")));
        assert!(is_antigravity_ungated(None));
        assert!(!is_antigravity_ungated(Some("2.33.0")));

        let mut detector = PostHocCollisionDetector::new();
        let t0 = 1_760_000_000_000u64;

        let first = detector.record_edit(ObservedEdit {
            repo_root: "/repo".into(),
            rel_path: "src/shared.rs".into(),
            session_id: "codex-thread-1".into(),
            provider: "codex".into(),
            worktree: "/repo/.wt/codex".into(),
            ungated: false,
            observed_at_ms: t0,
        });
        assert!(first.is_empty());

        let second = detector.record_edit(ObservedEdit {
            repo_root: "/repo".into(),
            rel_path: "src/shared.rs".into(),
            session_id: "agy-session-1".into(),
            provider: "antigravity".into(),
            worktree: "/repo/.wt/agy".into(),
            ungated: is_antigravity_ungated(Some("2.32.1")),
            observed_at_ms: t0 + 2_000,
        });
        assert_eq!(second.len(), 1);
        let alert = &second[0];
        assert!(alert.advisory);
        assert_eq!(alert.rel_path, "src/shared.rs");
        assert_eq!(alert.provider_a, "codex");
        assert_eq!(alert.provider_b, "antigravity");
        assert!(alert.ungated_b);

        // Alerts are queryable for both sessions.
        assert_eq!(
            detector
                .alerts_for_session(Some("agy-session-1"), "/repo/.wt/agy", t0 + 3_000)
                .len(),
            1
        );
        assert_eq!(
            detector
                .alerts_for_session(Some("codex-thread-1"), "/repo/.wt/codex", t0 + 3_000)
                .len(),
            1
        );

        // Cooldown prevents duplicate spam within ALERT_COOLDOWN_MS.
        let dup = detector.record_edit(ObservedEdit {
            repo_root: "/repo".into(),
            rel_path: "src/shared.rs".into(),
            session_id: "agy-session-1".into(),
            provider: "antigravity".into(),
            worktree: "/repo/.wt/agy".into(),
            ungated: true,
            observed_at_ms: t0 + 5_000,
        });
        assert!(dup.is_empty());
    }

    #[test]
    fn same_session_editing_twice_never_triggers_collision() {
        let mut detector = PostHocCollisionDetector::new();
        let t0 = 1_760_000_000_000u64;
        for dt in [0, 1_000] {
            let alerts = detector.record_edit(ObservedEdit {
                repo_root: "/repo".into(),
                rel_path: "src/a.rs".into(),
                session_id: "agy-1".into(),
                provider: "antigravity".into(),
                worktree: "/repo".into(),
                ungated: true,
                observed_at_ms: t0 + dt,
            });
            assert!(alerts.is_empty());
        }
    }
}
