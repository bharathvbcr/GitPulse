//! Dedicated local telemetry broker service.
//!
//! Centralizes Mavi wire events, vendor transcript tailers (Claude, Codex
//! `~/.codex/sessions`, Antigravity `peers.json`, Cursor, DevCouncil, Manvi),
//! and scoped cross-platform worktree file-change attribution into a bounded
//! localhost-only store backed by the repository WAL event ledger.
//!
//! Strictly local: zero cloud sync and zero remote telemetry export.

pub mod adapters;
pub mod attribution;
pub mod socket;

use adapters::{adapter_for_kind, normalize_turn_state};
use attribution::{
    attribute_worktree_write, comparable_worktree_key, normalize_rel_path, parse_unified_diff,
    relative_to_worktree, worktree_contains, AttributionCandidate, BrokerFileDiff,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{OnceLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum tracked sessions in memory to keep broker overhead strictly bounded.
pub const MAX_BROKER_SESSIONS: usize = 128;
/// Maximum modified files retained per session.
pub const MAX_FILES_PER_SESSION: usize = 64;
/// Maximum plan steps retained per session.
pub const MAX_PLAN_STEPS_PER_SESSION: usize = 128;
/// Maximum age (ms) for a session to remain in the active broker snapshot.
pub const SESSION_STALE_AFTER_MS: u64 = 30 * 60 * 1000;

/// Status of a single normalized execution plan step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStepStatus {
    Pending,
    InProgress,
    Completed,
}

/// One normalized execution plan step consumed by `MaviProgress.svelte` and
/// `AgentsView.svelte`'s Live Follow drawer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrokerPlanStep {
    pub id: String,
    pub content: String,
    pub status: PlanStepStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_form: Option<String>,
}

/// How an adapter updates a session's execution plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrokerPlanUpdate {
    Replace(Vec<BrokerPlanStep>),
    Upsert(BrokerPlanStep),
    Patch {
        id: String,
        content: Option<String>,
        status: Option<PlanStepStatus>,
        active_form: Option<String>,
    },
}

/// One normalized telemetry event ingested into the broker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrokerEvent {
    SessionMeta {
        kind: String,
        pid: Option<u32>,
        session_id: Option<String>,
        cwd: Option<String>,
        entrypoint: Option<String>,
        state: Option<String>,
        at_ms: u64,
    },
    TurnState {
        kind: String,
        pid: Option<u32>,
        session_id: Option<String>,
        cwd: Option<String>,
        state: String,
        at_ms: u64,
    },
    Plan {
        kind: String,
        pid: Option<u32>,
        session_id: Option<String>,
        cwd: Option<String>,
        update: BrokerPlanUpdate,
        at_ms: u64,
    },
    FileDiffs {
        kind: String,
        pid: Option<u32>,
        session_id: Option<String>,
        cwd: Option<String>,
        diffs: Vec<BrokerFileDiff>,
        at_ms: u64,
    },
}

/// Wire snapshot for a single session observed by the local telemetry broker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrokerSessionSnapshot {
    pub key: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<String>,
    /// Normalized turn state: `"working"`, `"needs_you"`, `"idle"`, `"done"`, or `"unknown"`.
    pub state: String,
    pub started_at_ms: u64,
    pub updated_at_ms: u64,
    pub plan: Vec<BrokerPlanStep>,
    pub files: Vec<BrokerFileDiff>,
    pub added_lines: u32,
    pub removed_lines: u32,
}

/// Top-level wire snapshot returned by `cmd_telemetry_broker_snapshot`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrokerSnapshot {
    pub live: bool,
    pub updated_at_ms: u64,
    pub sessions: Vec<BrokerSessionSnapshot>,
}

/// Session enrichment lookup returned to `insights::live_sessions`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerEnrichment {
    pub session_id: Option<String>,
    pub state: String,
    pub entrypoint: Option<String>,
    pub cwd: Option<String>,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone)]
struct SessionRecord {
    key: String,
    kind: String,
    pid: Option<u32>,
    session_id: Option<String>,
    cwd: Option<String>,
    entrypoint: Option<String>,
    state: String,
    started_at_ms: u64,
    updated_at_ms: u64,
    plan: Vec<BrokerPlanStep>,
    files: HashMap<String, BrokerFileDiff>,
}

impl SessionRecord {
    fn to_snapshot(&self) -> BrokerSessionSnapshot {
        let mut files: Vec<BrokerFileDiff> = self.files.values().cloned().collect();
        files.sort_by(|a, b| {
            b.updated_at_ms
                .cmp(&a.updated_at_ms)
                .then_with(|| a.path.cmp(&b.path))
        });
        let added_lines = files
            .iter()
            .fold(0u32, |acc, f| acc.saturating_add(f.added));
        let removed_lines = files
            .iter()
            .fold(0u32, |acc, f| acc.saturating_add(f.removed));
        BrokerSessionSnapshot {
            key: self.key.clone(),
            kind: self.kind.clone(),
            pid: self.pid,
            session_id: self.session_id.clone(),
            cwd: self.cwd.clone(),
            entrypoint: self.entrypoint.clone(),
            state: self.state.clone(),
            started_at_ms: self.started_at_ms,
            updated_at_ms: self.updated_at_ms,
            plan: self.plan.clone(),
            files,
            added_lines,
            removed_lines,
        }
    }
}

/// Localhost-only telemetry broker state.
#[derive(Default)]
pub struct TelemetryBroker {
    inner: RwLock<BrokerInner>,
}

#[derive(Default)]
struct BrokerInner {
    sessions: HashMap<String, SessionRecord>,
    updated_at_ms: u64,
}

static GLOBAL_BROKER: OnceLock<TelemetryBroker> = OnceLock::new();

/// Returns the process-wide local telemetry broker singleton.
pub fn global() -> &'static TelemetryBroker {
    GLOBAL_BROKER.get_or_init(TelemetryBroker::new)
}

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl TelemetryBroker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ingests one normalized [`BrokerEvent`] and optionally appends a compact
    /// record into the repository WAL event ledger when `ledger_repo` is `Some`.
    pub fn ingest(&self, event: BrokerEvent, ledger_repo: Option<&str>) {
        let ledger_draft = {
            let Ok(mut guard) = self.inner.write() else {
                return;
            };
            let (kind, pid, session_id, cwd, at_ms) = match &event {
                BrokerEvent::SessionMeta {
                    kind,
                    pid,
                    session_id,
                    cwd,
                    at_ms,
                    ..
                }
                | BrokerEvent::TurnState {
                    kind,
                    pid,
                    session_id,
                    cwd,
                    at_ms,
                    ..
                }
                | BrokerEvent::Plan {
                    kind,
                    pid,
                    session_id,
                    cwd,
                    at_ms,
                    ..
                }
                | BrokerEvent::FileDiffs {
                    kind,
                    pid,
                    session_id,
                    cwd,
                    at_ms,
                    ..
                } => (kind.clone(), *pid, session_id.clone(), cwd.clone(), *at_ms),
            };

            let key = resolve_or_create_key(
                &guard.sessions,
                &kind,
                pid,
                session_id.as_deref(),
                cwd.as_deref(),
            );
            guard.updated_at_ms = guard.updated_at_ms.max(at_ms);

            // Evict oldest session if at capacity and inserting a new key.
            if !guard.sessions.contains_key(&key) && guard.sessions.len() >= MAX_BROKER_SESSIONS {
                if let Some(oldest_key) = guard
                    .sessions
                    .iter()
                    .min_by_key(|(_, r)| r.updated_at_ms)
                    .map(|(k, _)| k.clone())
                {
                    guard.sessions.remove(&oldest_key);
                }
            }

            let rec = guard
                .sessions
                .entry(key.clone())
                .or_insert_with(|| SessionRecord {
                    key: key.clone(),
                    kind: kind.clone(),
                    pid,
                    session_id: session_id.clone(),
                    cwd: cwd.clone(),
                    entrypoint: None,
                    state: "unknown".into(),
                    started_at_ms: at_ms,
                    updated_at_ms: at_ms,
                    plan: Vec::new(),
                    files: HashMap::new(),
                });

            if rec.pid.is_none() {
                rec.pid = pid;
            }
            if rec.session_id.is_none() {
                rec.session_id = session_id.clone();
            }
            if rec.cwd.is_none() {
                rec.cwd = cwd.clone();
            }
            rec.updated_at_ms = rec.updated_at_ms.max(at_ms);

            match event {
                BrokerEvent::SessionMeta {
                    entrypoint, state, ..
                } => {
                    if let Some(ep) = entrypoint.filter(|s| !s.is_empty()) {
                        rec.entrypoint = Some(ep);
                    }
                    if let Some(st) = state {
                        rec.state = normalize_turn_state(&st).into();
                    }
                    build_ledger_draft(ledger_repo, rec, "telemetry.session", None)
                }
                BrokerEvent::TurnState { state, .. } => {
                    rec.state = normalize_turn_state(&state).into();
                    let detail = serde_json::json!({ "state": rec.state }).to_string();
                    build_ledger_draft(ledger_repo, rec, "telemetry.turn_state", Some(detail))
                }
                BrokerEvent::Plan { update, .. } => {
                    apply_plan_update(&mut rec.plan, update);
                    let detail = serde_json::json!({ "steps": rec.plan.len() }).to_string();
                    build_ledger_draft(ledger_repo, rec, "telemetry.plan", Some(detail))
                }
                BrokerEvent::FileDiffs { diffs, .. } => {
                    let wt = rec.cwd.clone().unwrap_or_default();
                    let count = diffs.len();
                    for mut d in diffs {
                        if !wt.is_empty() {
                            d.path = relative_to_worktree(&wt, &d.path);
                        } else {
                            d.path = normalize_rel_path(&d.path);
                        }
                        if d.path.is_empty() {
                            continue;
                        }
                        if !rec.files.contains_key(&d.path)
                            && rec.files.len() >= MAX_FILES_PER_SESSION
                        {
                            continue;
                        }
                        rec.files.insert(d.path.clone(), d);
                    }
                    let detail = serde_json::json!({ "files": count }).to_string();
                    build_ledger_draft(ledger_repo, rec, "telemetry.diff", Some(detail))
                }
            }
        };

        if let Some(draft) = ledger_draft {
            // Best-effort WAL append; never panics or blocks telemetry state.
            let _ = crate::ledger::append(draft);
        }
    }

    /// Parses and ingests a raw vendor transcript or wire line via the isolated
    /// adapter for `kind`. Unknown kinds or malformed JSON degrade safely.
    pub fn ingest_vendor_line(
        &self,
        kind: &str,
        line: &str,
        fallback_pid: Option<u32>,
        fallback_session_id: Option<&str>,
        fallback_cwd: Option<&str>,
        now_ms: u64,
        ledger_repo: Option<&str>,
    ) {
        let Some(adapter) = adapter_for_kind(kind) else {
            return;
        };
        let events = adapter.parse_line(line, now_ms);
        for mut ev in events {
            fill_fallbacks(&mut ev, fallback_pid, fallback_session_id, fallback_cwd);
            self.ingest(ev, ledger_repo);
        }
    }

    /// Attributes a cross-platform worktree file write (from watcher or socket)
    /// to the matching session by PID or worktree+recency window.
    pub fn record_worktree_file_change(
        &self,
        worktree_path: &str,
        rel_or_abs_path: &str,
        writer_pid: Option<u32>,
        unified_diff: Option<&str>,
        source: &str,
        now_ms: u64,
    ) -> Option<String> {
        let candidates: Vec<AttributionCandidate> = {
            let Ok(guard) = self.inner.read() else {
                return None;
            };
            guard
                .sessions
                .values()
                .filter_map(|r| {
                    Some(AttributionCandidate {
                        key: r.key.clone(),
                        pid: r.pid,
                        worktree_path: r.cwd.clone()?,
                        updated_at_ms: r.updated_at_ms,
                        active: r.state == "working" || r.state == "needs_you",
                    })
                })
                .collect()
        };

        let target_key = attribute_worktree_write(&candidates, worktree_path, writer_pid, now_ms)?;
        let rel_path = relative_to_worktree(worktree_path, rel_or_abs_path);
        if rel_path.is_empty() {
            return None;
        }

        let diffs = if let Some(diff_text) = unified_diff.filter(|s| !s.trim().is_empty()) {
            parse_unified_diff(diff_text, &[rel_path.clone()], now_ms, source)
        } else {
            vec![BrokerFileDiff {
                path: rel_path.clone(),
                added: 0,
                removed: 0,
                binary: false,
                hunks: Vec::new(),
                updated_at_ms: now_ms,
                source: source.to_owned(),
            }]
        };

        let Ok(mut guard) = self.inner.write() else {
            return None;
        };
        guard.updated_at_ms = guard.updated_at_ms.max(now_ms);
        if let Some(rec) = guard.sessions.get_mut(&target_key) {
            rec.updated_at_ms = rec.updated_at_ms.max(now_ms);
            for d in diffs {
                if !rec.files.contains_key(&d.path) && rec.files.len() >= MAX_FILES_PER_SESSION {
                    continue;
                }
                // Preserve existing hunks if the new watcher event has no diff text.
                if d.hunks.is_empty() {
                    if let Some(existing) = rec.files.get_mut(&d.path) {
                        existing.updated_at_ms = now_ms;
                        continue;
                    }
                }
                rec.files.insert(d.path.clone(), d);
            }
            return Some(target_key);
        }
        None
    }

    /// Looks up broker enrichment for a live process scan row (`live_sessions.rs`).
    ///
    /// Matches by PID first, then by `(kind, session_id)`, then by unique
    /// `(kind, cwd)` match.
    pub fn enrichment_for(
        &self,
        kind: &str,
        pid: u32,
        session_id: Option<&str>,
        cwd: &str,
    ) -> Option<BrokerEnrichment> {
        let Ok(guard) = self.inner.read() else {
            return None;
        };
        let norm_kind = kind.trim().to_ascii_lowercase();
        let to_enrichment = |r: &SessionRecord| BrokerEnrichment {
            session_id: r.session_id.clone(),
            state: r.state.clone(),
            entrypoint: r.entrypoint.clone(),
            cwd: r.cwd.clone(),
            updated_at_ms: r.updated_at_ms,
        };

        if let Some(rec) = guard
            .sessions
            .values()
            .find(|r| r.kind == norm_kind && r.pid == Some(pid))
        {
            return Some(to_enrichment(rec));
        }

        if let Some(sid) = session_id.filter(|s| !s.is_empty()) {
            if let Some(rec) = guard
                .sessions
                .values()
                .find(|r| r.kind == norm_kind && r.session_id.as_deref() == Some(sid))
            {
                return Some(to_enrichment(rec));
            }
        }

        let mut cwd_matches: Vec<&SessionRecord> = guard
            .sessions
            .values()
            .filter(|r| {
                r.kind == norm_kind
                    && r.cwd
                        .as_deref()
                        .is_some_and(|rc| worktree_contains(rc, cwd) || worktree_contains(cwd, rc))
            })
            .collect();
        if cwd_matches.len() == 1 {
            return Some(to_enrichment(cwd_matches.remove(0)));
        }
        None
    }

    /// Returns a point-in-time snapshot of all non-stale broker sessions.
    pub fn snapshot(&self, now_ms: u64) -> BrokerSnapshot {
        let Ok(guard) = self.inner.read() else {
            return BrokerSnapshot::default();
        };
        let mut sessions: Vec<BrokerSessionSnapshot> = guard
            .sessions
            .values()
            .filter(|r| now_ms.saturating_sub(r.updated_at_ms) <= SESSION_STALE_AFTER_MS)
            .map(SessionRecord::to_snapshot)
            .collect();
        sessions.sort_by(|a, b| {
            b.updated_at_ms
                .cmp(&a.updated_at_ms)
                .then_with(|| a.key.cmp(&b.key))
        });
        BrokerSnapshot {
            live: true,
            updated_at_ms: guard.updated_at_ms.max(now_ms),
            sessions,
        }
    }

    /// Clears all in-memory sessions (used in tests).
    #[cfg(test)]
    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.write() {
            guard.sessions.clear();
            guard.updated_at_ms = 0;
        }
    }
}

fn resolve_or_create_key(
    sessions: &HashMap<String, SessionRecord>,
    kind: &str,
    pid: Option<u32>,
    session_id: Option<&str>,
    cwd: Option<&str>,
) -> String {
    let norm_kind = kind.trim().to_ascii_lowercase();
    if let Some(sid) = session_id.filter(|s| !s.is_empty()) {
        if let Some((k, _)) = sessions
            .iter()
            .find(|(_, r)| r.kind == norm_kind && r.session_id.as_deref() == Some(sid))
        {
            return k.clone();
        }
    }
    if let Some(p) = pid {
        if let Some((k, _)) = sessions
            .iter()
            .find(|(_, r)| r.kind == norm_kind && r.pid == Some(p))
        {
            return k.clone();
        }
    }
    if let Some(sid) = session_id.filter(|s| !s.is_empty()) {
        return format!("{norm_kind}:sid:{sid}");
    }
    if let Some(p) = pid {
        return format!("{norm_kind}:pid:{p}");
    }
    if let Some(c) = cwd.filter(|s| !s.is_empty()) {
        return format!("{norm_kind}:cwd:{}", comparable_worktree_key(c));
    }
    format!("{norm_kind}:anon")
}

fn fill_fallbacks(
    ev: &mut BrokerEvent,
    fallback_pid: Option<u32>,
    fallback_session_id: Option<&str>,
    fallback_cwd: Option<&str>,
) {
    let (pid, session_id, cwd) = match ev {
        BrokerEvent::SessionMeta {
            pid,
            session_id,
            cwd,
            ..
        }
        | BrokerEvent::TurnState {
            pid,
            session_id,
            cwd,
            ..
        }
        | BrokerEvent::Plan {
            pid,
            session_id,
            cwd,
            ..
        }
        | BrokerEvent::FileDiffs {
            pid,
            session_id,
            cwd,
            ..
        } => (pid, session_id, cwd),
    };
    if pid.is_none() {
        *pid = fallback_pid;
    }
    if session_id.is_none() {
        *session_id = fallback_session_id
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
    if cwd.is_none() {
        *cwd = fallback_cwd.filter(|s| !s.is_empty()).map(str::to_owned);
    }
}

fn apply_plan_update(plan: &mut Vec<BrokerPlanStep>, update: BrokerPlanUpdate) {
    match update {
        BrokerPlanUpdate::Replace(mut steps) => {
            steps.truncate(MAX_PLAN_STEPS_PER_SESSION);
            *plan = steps;
        }
        BrokerPlanUpdate::Upsert(step) => {
            if let Some(existing) = plan.iter_mut().find(|s| s.id == step.id) {
                *existing = step;
            } else if plan.len() < MAX_PLAN_STEPS_PER_SESSION {
                plan.push(step);
            }
        }
        BrokerPlanUpdate::Patch {
            id,
            content,
            status,
            active_form,
        } => {
            if let Some(existing) = plan.iter_mut().find(|s| s.id == id) {
                if let Some(c) = content {
                    existing.content = c;
                }
                if let Some(st) = status {
                    existing.status = st;
                }
                if let Some(af) = active_form {
                    existing.active_form = Some(af);
                }
            }
        }
    }
}

fn build_ledger_draft(
    ledger_repo: Option<&str>,
    rec: &SessionRecord,
    action: &str,
    detail_json: Option<String>,
) -> Option<crate::ledger::Draft> {
    let repo_path = ledger_repo.filter(|s| !s.trim().is_empty())?;
    if !Path::new(repo_path).exists() {
        return None;
    }
    Some(crate::ledger::Draft {
        repo_path: repo_path.to_owned(),
        worktree_path: rec.cwd.clone(),
        actor_kind: Some(crate::ledger::ActorKind::Agent),
        actor_id: Some(rec.kind.clone()),
        session_id: rec.session_id.clone(),
        task_id: None,
        action: action.to_owned(),
        object: Some(rec.key.clone()),
        argv_json: None,
        outcome: Some(crate::ledger::Outcome::Ok),
        verdict_json: None,
        before_ref: None,
        after_ref: None,
        duration_ms: None,
        detail_json,
        event_stamp: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use adapters::TranscriptTailer;

    #[test]
    fn ingests_all_six_agent_kinds_with_sessions_plans_and_diffs() {
        let broker = TelemetryBroker::new();
        let now = 1_750_000_000_000u64;

        // 1. Claude: TodoWrite + structuredPatch
        broker.ingest_vendor_line(
            "claude",
            r#"{"type":"assistant","sessionId":"cl-1","pid":101,"cwd":"/repo/wt-claude","message":{"content":[{"type":"tool_use","id":"tu-1","name":"TodoWrite","input":{"todos":[{"id":"1","content":"Audit broker","status":"completed"},{"id":"2","content":"Wire drawer","status":"in_progress"}]}}]}}"#,
            None,
            None,
            None,
            now,
            None,
        );
        broker.ingest_vendor_line(
            "claude",
            r#"{"type":"user","sessionId":"cl-1","pid":101,"cwd":"/repo/wt-claude","tool_use_result":{"filePath":"/repo/wt-claude/src/app.ts","structuredPatch":[{"oldStart":1,"oldLines":1,"newStart":1,"newLines":2,"lines":[" const a = 1;","+const b = 2;"]}]}}"#,
            None,
            None,
            None,
            now + 10,
            None,
        );

        // 2. Codex: session_meta + plan_update + mavi_codex_diff
        broker.ingest_vendor_line(
            "codex",
            r#"{"type":"session_meta","pid":102,"payload":{"id":"cx-2","cwd":"/repo/wt-codex","originator":"codex-cli"}}"#,
            None,
            None,
            None,
            now + 20,
            None,
        );
        broker.ingest_vendor_line(
            "codex",
            r#"{"type":"turn/plan/updated","session_id":"cx-2","pid":102,"cwd":"/repo/wt-codex","plan":[{"id":"p1","step":"Initialize socket","status":"completed"},{"id":"p2","step":"Stream diffs","status":"in_progress"}]}"#,
            None,
            None,
            None,
            now + 30,
            None,
        );
        broker.ingest_vendor_line(
            "codex",
            r#"{"type":"mavi_codex_diff","session_id":"cx-2","pid":102,"cwd":"/repo/wt-codex","files":["src/lib.rs"],"diff":"@@ -10,2 +10,3 @@\n fn run() {\n-    old();\n+    new_a();\n+    new_b();\n }\n"}"#,
            None,
            None,
            None,
            now + 40,
            None,
        );

        // 3. Antigravity
        broker.ingest_vendor_line(
            "antigravity",
            r#"{"sessionId":"ag-3","pid":103,"cwd":"/repo/wt-agy","status":"working","plan":[{"content":"Sync tokens","status":"in_progress"}]}"#,
            None,
            None,
            None,
            now + 50,
            None,
        );

        // 4. Cursor
        broker.ingest_vendor_line(
            "cursor",
            r#"{"composerId":"cu-4","pid":104,"cwd":"/repo/wt-cursor","status":"needs_you","plan":[{"content":"Fix auth refresh","status":"pending"}]}"#,
            None,
            None,
            None,
            now + 60,
            None,
        );

        // 5. DevCouncil
        broker.ingest_vendor_line(
            "devcouncil",
            r#"{"run_id":"dc-5","pid":105,"cwd":"/repo/wt-dc","status":"idle","plan":[{"content":"Check deps","status":"completed"}]}"#,
            None,
            None,
            None,
            now + 70,
            None,
        );

        // 6. Manvi / ACP
        broker.ingest_vendor_line(
            "manvi",
            r#"{"type":"mavi_acp_plan","session_id":"mv-6","pid":106,"cwd":"/repo/wt-manvi","entries":[{"content":"Verify policy","status":"in_progress"}]}"#,
            None,
            None,
            None,
            now + 80,
            None,
        );

        let snap = broker.snapshot(now + 100);
        assert!(snap.live);
        assert_eq!(snap.sessions.len(), 6);

        let by_kind: HashMap<&str, &BrokerSessionSnapshot> =
            snap.sessions.iter().map(|s| (s.kind.as_str(), s)).collect();

        assert_eq!(by_kind["claude"].session_id.as_deref(), Some("cl-1"));
        assert_eq!(by_kind["claude"].plan.len(), 2);
        assert_eq!(by_kind["claude"].added_lines, 1);

        assert_eq!(by_kind["codex"].session_id.as_deref(), Some("cx-2"));
        assert_eq!(by_kind["codex"].state, "working");
        assert_eq!(by_kind["codex"].plan.len(), 2);
        assert_eq!(by_kind["codex"].added_lines, 2);
        assert_eq!(by_kind["codex"].removed_lines, 1);

        assert_eq!(by_kind["antigravity"].session_id.as_deref(), Some("ag-3"));
        assert_eq!(by_kind["cursor"].session_id.as_deref(), Some("cu-4"));
        assert_eq!(by_kind["cursor"].state, "needs_you");
        assert_eq!(by_kind["devcouncil"].session_id.as_deref(), Some("dc-5"));
        assert_eq!(by_kind["devcouncil"].state, "idle");
        assert_eq!(by_kind["manvi"].session_id.as_deref(), Some("mv-6"));
        assert_eq!(by_kind["manvi"].plan.len(), 1);
    }

    #[test]
    fn malformed_vendor_lines_degrade_gracefully_without_panicking() {
        let broker = TelemetryBroker::new();
        let now = 1_750_000_000_000u64;

        broker.ingest_vendor_line("codex", "{not json", Some(200), None, None, now, None);
        broker.ingest_vendor_line(
            "cursor",
            r#"{"sessionId":"cu-weird","pid":201,"cwd":"/repo/wt","status":"cosmic_ray_v9"}"#,
            None,
            None,
            None,
            now + 1,
            None,
        );
        let enrich = broker
            .enrichment_for("cursor", 201, None, "/repo/wt")
            .expect("enrichment should exist");
        assert_eq!(enrich.session_id.as_deref(), Some("cu-weird"));
        assert_eq!(enrich.state, "unknown");
    }

    #[test]
    fn incremental_tailer_and_worktree_attribution_work_cross_platform() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("rollout.jsonl");
        std::fs::write(
            &log_path,
            "{\"type\":\"session_meta\",\"pid\":303,\"payload\":{\"id\":\"cx-tail\",\"cwd\":\"/repo/wt-tail\"}}\n",
        )
        .unwrap();

        let broker = TelemetryBroker::new();
        let mut tailer = TranscriptTailer::new();
        let adapter = adapter_for_kind("codex").unwrap();
        let now = 1_750_000_000_000u64;

        for ev in tailer.tail_file(&log_path, adapter.as_ref(), now) {
            broker.ingest(ev, None);
        }

        let attributed = broker.record_worktree_file_change(
            "/repo/wt-tail",
            "/repo/wt-tail/src/main.rs",
            None,
            Some("@@ -1,1 +1,2 @@\n fn main() {}\n+// broker\n"),
            "watcher",
            now + 500,
        );
        assert!(attributed.is_some());

        let snap = broker.snapshot(now + 1000);
        assert_eq!(snap.sessions.len(), 1);
        assert_eq!(snap.sessions[0].files.len(), 1);
        assert_eq!(snap.sessions[0].files[0].path, "src/main.rs");
        assert_eq!(snap.sessions[0].added_lines, 1);
    }
}
