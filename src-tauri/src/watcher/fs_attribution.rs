//! Bounded per-worktree filesystem attribution fallback.
//!
//! When a worktree receives file writes from the native filesystem watcher and
//! a **single** active session owns that worktree without transcript parser
//! coverage (i.e. non-Claude and non-Codex providers such as Cursor,
//! Antigravity, or generic terminal agents), this observer:
//! 1. Emits `session.edit` provenance candidates into the repository's ledger
//!    with a distinct `detail_json.source = "fs_observer"` tag (only when the
//!    ledger is already initialized — never mutating plain Git repositories).
//! 2. Records bounded recent-write timestamps and file paths per worktree so
//!    `insights::live_sessions` can derive live `state` (`running`/`idle`) with
//!    `state_source = "fs"` and populate `SessionRow.recent_files`.
//! 3. Feeds the edit into `insights::post_hoc_collision` so parallel edits
//!    across ungated sessions trigger non-blocking collision warnings.
//!
//! Fail-closed rule: if more than one active session OR a human editor shares
//! the worktree, attribution fails closed to [`FsAttributionOutcome::AmbiguousSessions`]
//! (`"ambiguous_sessions"`) and emits NO `session.edit` row.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::insights::post_hoc_collision::{self, ObservedEdit, PostHocCollisionAlert};
use crate::ledger::{self, ActorKind, Draft, EventStamp, Outcome};

/// Distinct `detail_json.source` tag for filesystem-observed edits.
pub const FS_OBSERVER_SOURCE: &str = "fs_observer";
/// Fail-closed reason tag when multiple sessions or a human editor share a worktree.
pub const AMBIGUOUS_SESSIONS_REASON: &str = "ambiguous_sessions";

/// Maximum worktrees tracked in the bounded FS observer registry.
const MAX_TRACKED_WORKTREES: usize = super::MAX_WATCHES;
/// Maximum recent writes retained per worktree.
const MAX_RECENT_WRITES_PER_WORKTREE: usize = 64;
/// Deduplication window for rapid successive writes to the same file (1s).
const DEDUP_WINDOW_MS: u64 = 1_000;

/// Providers covered by structured transcript parsers in `ingest::source`.
pub fn has_transcript_parser(provider_kind: &str) -> bool {
    matches!(
        provider_kind.trim().to_ascii_lowercase().as_str(),
        "claude" | "claude-code" | "codex"
    )
}

/// Minimal descriptor of an active session attributed to a worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeActiveSession {
    pub session_id: String,
    pub provider: String,
    pub worktree: String,
    pub ungated: bool,
}

/// Recent file write observed in a worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentWorktreeWrite {
    pub rel_path: String,
    pub observed_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// Bounded activity summary for one worktree, consumed by `live_sessions`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorktreeFsActivity {
    pub worktree: String,
    pub last_write_ms: Option<u64>,
    pub recent_files: Vec<String>,
    pub last_session_id: Option<String>,
    pub ambiguous: bool,
}

/// Result of attempting to attribute a batch of filesystem writes in a worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsAttributionOutcome {
    /// No active agent session owns the worktree.
    NoActiveSession,
    /// More than one active session or a human editor shares the worktree;
    /// failed closed without emitting `session.edit`.
    AmbiguousSessions {
        reason: &'static str,
        session_ids: Vec<String>,
        human_editor_active: bool,
    },
    /// Sole owner is already covered by a structured transcript parser (Claude/Codex).
    CoveredByTranscript {
        session_id: String,
        provider: String,
    },
    /// Single non-transcript owner: emitted `session.edit` candidates.
    Attributed {
        session_id: String,
        provider: String,
        recorded_paths: Vec<String>,
        ledger_rows_written: usize,
        collision_alerts: Vec<PostHocCollisionAlert>,
    },
}

#[derive(Default)]
struct WorktreeSlot {
    writes: VecDeque<RecentWorktreeWrite>,
    last_seen_by_path: HashMap<String, u64>,
    last_write_ms: Option<u64>,
    last_session_id: Option<String>,
    ambiguous: bool,
}

/// Bounded per-worktree filesystem observer.
#[derive(Default)]
pub struct FsAttributionObserver {
    worktrees: HashMap<String, WorktreeSlot>,
    publish_collisions: bool,
}

impl FsAttributionObserver {
    pub fn new() -> Self {
        Self {
            worktrees: HashMap::new(),
            publish_collisions: true,
        }
    }

    #[cfg(test)]
    fn without_global_collisions() -> Self {
        Self {
            worktrees: HashMap::new(),
            publish_collisions: false,
        }
    }

    /// Processes worktree-relative modified paths for `worktree_path`.
    pub fn observe_writes(
        &mut self,
        repo_root: &str,
        worktree_path: &str,
        rel_paths: &[String],
        active_sessions: &[WorktreeActiveSession],
        human_editor_active: bool,
        now_ms: u64,
    ) -> FsAttributionOutcome {
        let filtered: Vec<String> = rel_paths
            .iter()
            .filter_map(|p| sanitize_worktree_rel_path(p))
            .collect();
        if filtered.is_empty() {
            return FsAttributionOutcome::NoActiveSession;
        }

        if !self.worktrees.contains_key(worktree_path)
            && self.worktrees.len() >= MAX_TRACKED_WORKTREES
        {
            self.evict_oldest_worktree();
        }
        let slot = self.worktrees.entry(worktree_path.to_string()).or_default();

        // Fail closed if more than one active session OR a human editor shares the worktree.
        if human_editor_active || active_sessions.len() > 1 {
            slot.ambiguous = true;
            slot.last_write_ms = Some(now_ms);
            slot.last_session_id = None;
            return FsAttributionOutcome::AmbiguousSessions {
                reason: AMBIGUOUS_SESSIONS_REASON,
                session_ids: active_sessions
                    .iter()
                    .map(|s| s.session_id.clone())
                    .collect(),
                human_editor_active,
            };
        }

        let Some(owner) = active_sessions.first() else {
            slot.ambiguous = false;
            return FsAttributionOutcome::NoActiveSession;
        };

        slot.ambiguous = false;

        // Track recent writes for live_sessions (for all single-owner sessions).
        let mut fresh_paths = Vec::new();
        for rel in filtered {
            if slot
                .last_seen_by_path
                .get(&rel)
                .is_some_and(|prev| now_ms.saturating_sub(*prev) < DEDUP_WINDOW_MS)
            {
                continue;
            }
            slot.last_seen_by_path.insert(rel.clone(), now_ms);
            if slot.writes.len() >= MAX_RECENT_WRITES_PER_WORKTREE {
                slot.writes.pop_front();
            }
            slot.writes.push_back(RecentWorktreeWrite {
                rel_path: rel.clone(),
                observed_at_ms: now_ms,
                session_id: Some(owner.session_id.clone()),
            });
            slot.last_write_ms = Some(now_ms);
            slot.last_session_id = Some(owner.session_id.clone());
            fresh_paths.push(rel);
        }

        if has_transcript_parser(&owner.provider) {
            return FsAttributionOutcome::CoveredByTranscript {
                session_id: owner.session_id.clone(),
                provider: owner.provider.clone(),
            };
        }

        let mut ledger_rows_written = 0usize;
        let mut collision_alerts = Vec::new();
        let ledger_ready = ledger::is_initialised(repo_root);
        for rel in &fresh_paths {
            let abs_path = format!("{}/{}", worktree_path.trim_end_matches('/'), rel);
            if ledger_ready {
                let detail = serde_json::json!({
                    "source": FS_OBSERVER_SOURCE,
                    "tool": "Edit",
                    "attribution": "single_worktree_owner",
                    "worktree": worktree_path,
                    "rel_path": rel,
                });
                let draft = Draft {
                    repo_path: repo_root.to_string(),
                    worktree_path: (repo_root != worktree_path).then(|| worktree_path.to_string()),
                    action: "session.edit".to_string(),
                    object: Some(abs_path),
                    session_id: Some(owner.session_id.clone()),
                    actor_kind: Some(ActorKind::Agent),
                    actor_id: Some(owner.provider.clone()),
                    outcome: Some(Outcome::Ok),
                    detail_json: Some(detail.to_string()),
                    event_stamp: Some(EventStamp {
                        occurred_at: ledger::ids::iso8601_utc(now_ms),
                        occurred_at_basis: "fs".to_string(),
                        task_basis: "unbound".to_string(),
                    }),
                    ..Default::default()
                };
                if ledger::append(draft).is_ok() {
                    ledger_rows_written += 1;
                }
            }
            if self.publish_collisions {
                let alerts = post_hoc_collision::record_global_edit(ObservedEdit {
                    repo_root: repo_root.to_string(),
                    rel_path: rel.clone(),
                    session_id: owner.session_id.clone(),
                    provider: owner.provider.clone(),
                    worktree: worktree_path.to_string(),
                    // Filesystem-observed edits always come from ungated sessions.
                    ungated: true,
                    observed_at_ms: now_ms,
                });
                collision_alerts.extend(alerts);
            }
        }

        FsAttributionOutcome::Attributed {
            session_id: owner.session_id.clone(),
            provider: owner.provider.clone(),
            recorded_paths: fresh_paths,
            ledger_rows_written,
            collision_alerts,
        }
    }

    /// Snapshot of bounded FS activity per worktree for `live_sessions`.
    pub fn activity_snapshot(&self) -> HashMap<String, WorktreeFsActivity> {
        self.worktrees
            .iter()
            .map(|(wt, slot)| {
                let mut recent_files = Vec::new();
                for write in slot.writes.iter().rev() {
                    if !recent_files.contains(&write.rel_path) {
                        recent_files.push(write.rel_path.clone());
                        if recent_files.len() >= 10 {
                            break;
                        }
                    }
                }
                (
                    wt.clone(),
                    WorktreeFsActivity {
                        worktree: wt.clone(),
                        last_write_ms: slot.last_write_ms,
                        recent_files,
                        last_session_id: slot.last_session_id.clone(),
                        ambiguous: slot.ambiguous,
                    },
                )
            })
            .collect()
    }

    fn evict_oldest_worktree(&mut self) {
        if let Some(oldest_key) = self
            .worktrees
            .iter()
            .min_by_key(|(_, slot)| slot.last_write_ms.unwrap_or(0))
            .map(|(k, _)| k.clone())
        {
            self.worktrees.remove(&oldest_key);
        }
    }
}

fn global_observer() -> &'static Mutex<FsAttributionObserver> {
    static OBSERVER: OnceLock<Mutex<FsAttributionObserver>> = OnceLock::new();
    OBSERVER.get_or_init(|| Mutex::new(FsAttributionObserver::new()))
}

/// Returns a snapshot of recent per-worktree filesystem writes for `live_sessions`.
pub fn global_activity_snapshot() -> HashMap<String, WorktreeFsActivity> {
    let guard = global_observer()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.activity_snapshot()
}

/// Called by the watcher when settled worktree paths change.
/// Resolves active sessions via `live_sessions` without spawning `git`.
pub fn observe_watcher_paths(worktree_path: &str, rel_paths: &[String]) {
    if rel_paths.is_empty() || worktree_path.is_empty() {
        return;
    }
    let now_ms = ledger::ids::now_millis();
    let repo_root =
        resolve_ledger_repo_root(worktree_path).unwrap_or_else(|| worktree_path.to_string());
    let active =
        crate::insights::live_sessions::active_sessions_for_worktree(&repo_root, worktree_path);
    let mut guard = global_observer()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = guard.observe_writes(&repo_root, worktree_path, rel_paths, &active, false, now_ms);
}

fn resolve_ledger_repo_root(worktree_path: &str) -> Option<String> {
    let mut dir = Path::new(worktree_path);
    loop {
        let text = dir.to_str()?;
        if ledger::is_initialised(text) {
            return Some(text.to_string());
        }
        dir = dir.parent()?;
    }
}

fn sanitize_worktree_rel_path(raw: &str) -> Option<String> {
    let cleaned = raw
        .trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string();
    if cleaned.is_empty()
        || cleaned.starts_with(".git/")
        || cleaned == ".git"
        || cleaned.starts_with(".devcouncil/")
        || cleaned.contains("..")
    {
        return None;
    }
    Some(cleaned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_ledger(repo: &str) {
        ledger::append(Draft {
            repo_path: repo.to_string(),
            action: "session.spawn".into(),
            session_id: Some("init".into()),
            actor_kind: Some(ActorKind::System),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .unwrap();
    }

    #[test]
    fn single_non_transcript_session_emits_fs_observer_session_edit() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        init_ledger(repo);

        let mut obs = FsAttributionObserver::without_global_collisions();
        let sessions = vec![WorktreeActiveSession {
            session_id: "cursor-sess-1".into(),
            provider: "cursor".into(),
            worktree: repo.to_string(),
            ungated: true,
        }];
        let out = obs.observe_writes(
            repo,
            repo,
            &["src/app.ts".into(), ".git/index".into()],
            &sessions,
            false,
            1_760_000_000_000,
        );
        match out {
            FsAttributionOutcome::Attributed {
                session_id,
                provider,
                recorded_paths,
                ledger_rows_written,
                ..
            } => {
                assert_eq!(session_id, "cursor-sess-1");
                assert_eq!(provider, "cursor");
                assert_eq!(recorded_paths, vec!["src/app.ts"]);
                assert_eq!(ledger_rows_written, 1);
            }
            other => panic!("expected Attributed, got {other:?}"),
        }

        let edits: Vec<_> = ledger::tail(repo, 0, 50)
            .unwrap()
            .into_iter()
            .filter(|e| e.action == "session.edit")
            .collect();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].session_id.as_deref(), Some("cursor-sess-1"));
        assert_eq!(edits[0].actor_id.as_deref(), Some("cursor"));
        let detail: serde_json::Value =
            serde_json::from_str(edits[0].detail_json.as_deref().unwrap()).unwrap();
        assert_eq!(detail["source"], FS_OBSERVER_SOURCE);
        assert_eq!(detail["occurred_at_basis"], "fs");
    }

    #[test]
    fn two_sessions_in_one_worktree_fail_closed_to_ambiguous_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        init_ledger(repo);

        let mut obs = FsAttributionObserver::without_global_collisions();
        let sessions = vec![
            WorktreeActiveSession {
                session_id: "cursor-1".into(),
                provider: "cursor".into(),
                worktree: repo.to_string(),
                ungated: true,
            },
            WorktreeActiveSession {
                session_id: "agy-1".into(),
                provider: "antigravity".into(),
                worktree: repo.to_string(),
                ungated: true,
            },
        ];
        let out = obs.observe_writes(
            repo,
            repo,
            &["src/shared.rs".into()],
            &sessions,
            false,
            1_760_000_000_000,
        );
        assert_eq!(
            out,
            FsAttributionOutcome::AmbiguousSessions {
                reason: AMBIGUOUS_SESSIONS_REASON,
                session_ids: vec!["cursor-1".into(), "agy-1".into()],
                human_editor_active: false,
            }
        );

        let edits: Vec<_> = ledger::tail(repo, 0, 50)
            .unwrap()
            .into_iter()
            .filter(|e| e.action == "session.edit")
            .collect();
        assert!(edits.is_empty(), "must fail closed without misattributing");
    }

    #[test]
    fn human_editor_sharing_worktree_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        init_ledger(repo);

        let mut obs = FsAttributionObserver::without_global_collisions();
        let sessions = vec![WorktreeActiveSession {
            session_id: "agy-1".into(),
            provider: "antigravity".into(),
            worktree: repo.to_string(),
            ungated: true,
        }];
        let out = obs.observe_writes(
            repo,
            repo,
            &["src/file.rs".into()],
            &sessions,
            true,
            1_760_000_000_000,
        );
        assert_eq!(
            out,
            FsAttributionOutcome::AmbiguousSessions {
                reason: AMBIGUOUS_SESSIONS_REASON,
                session_ids: vec!["agy-1".into()],
                human_editor_active: true,
            }
        );
    }

    #[test]
    fn claude_and_codex_are_skipped_because_transcript_parsers_cover_them() {
        let mut obs = FsAttributionObserver::without_global_collisions();
        for provider in ["claude", "codex"] {
            let sessions = vec![WorktreeActiveSession {
                session_id: format!("{provider}-1"),
                provider: provider.into(),
                worktree: "/repo".into(),
                ungated: false,
            }];
            let out = obs.observe_writes(
                "/repo",
                "/repo",
                &["src/lib.rs".into()],
                &sessions,
                false,
                1_760_000_000_000,
            );
            assert!(
                matches!(out, FsAttributionOutcome::CoveredByTranscript { .. }),
                "expected CoveredByTranscript for {provider}, got {out:?}"
            );
        }
    }
}
