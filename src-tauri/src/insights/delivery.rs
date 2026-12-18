//! Local-first engineering delivery and agent-outcome analytics projection.
//!
//! Computes cycle time, pull request review/merge turnaround, verification pass
//! rate, rework rate, and agent cost-per-outcome completely offline from local
//! `workbench.sqlite`, `ledger.sqlite` (including `pr_timing_history`), and
//! local spend records (`crate::insights::spend`).

use crate::ipc_error::CommandError;
use crate::ledger::{get_pr_timing_history, query_readonly_page, EventQuery};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const MS_PER_HOUR: f64 = 3_600_000.0;
const NANO_USD_PER_USD: f64 = 1_000_000_000.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentOutcomeRow {
    pub agent_kind: String,
    pub completed_tasks: u64,
    pub verification_passed: u64,
    pub verification_total: u64,
    pub spend_usd: f64,
    pub spend_nano_usd: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_per_outcome_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeliveryMetrics {
    pub window_days: u32,
    pub tasks_total: u64,
    pub tasks_completed: u64,
    pub tasks_in_progress: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle_time_median_hours: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle_time_p90_hours: Option<f64>,
    pub cycle_time_sample_count: u64,
    pub pr_merged_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_review_latency_median_hours: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_merge_latency_median_hours: Option<f64>,
    pub pr_sample_count: u64,
    pub verification_total: u64,
    pub verification_passed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_pass_rate: Option<f64>,
    pub rework_task_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rework_rate: Option<f64>,
    pub total_spend_usd: f64,
    pub total_spend_nano_usd: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_per_completed_task_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_per_merged_pr_usd: Option<f64>,
    pub agent_outcomes: Vec<AgentOutcomeRow>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliverySourcesStatus {
    pub workbench: bool,
    pub ledger: bool,
    pub spend: bool,
    pub pr_history: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalDeliveryReport {
    pub repo_path: String,
    pub generated_at: String,
    pub offline: bool,
    pub metrics: DeliveryMetrics,
    pub sources_available: DeliverySourcesStatus,
    pub warnings: Vec<String>,
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

pub(crate) fn percentile_hours(values_ms: &mut [u64], pct: f64) -> Option<f64> {
    if values_ms.is_empty() {
        return None;
    }
    values_ms.sort_unstable();
    let n = values_ms.len();
    if n == 1 {
        return Some(round2(values_ms[0] as f64 / MS_PER_HOUR));
    }
    let rank = ((n - 1) as f64) * pct.clamp(0.0, 1.0);
    let lo = rank.floor() as usize;
    let hi = rank.ceil() as usize;
    let frac = rank - lo as f64;
    let ms = (values_ms[lo] as f64) * (1.0 - frac) + (values_ms[hi] as f64) * frac;
    Some(round2(ms / MS_PER_HOUR))
}

fn parse_timestamp_ms(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    crate::ledger::ids::parse_event_time(trimmed)
}

fn normalize_ts_ms(raw: i64) -> u64 {
    if raw <= 0 {
        return 0;
    }
    let val = raw as u64;
    // Heuristic: timestamps under 1e12 are Unix seconds; convert to milliseconds.
    if val < 1_000_000_000_000 {
        val.saturating_mul(1_000)
    } else {
        val
    }
}

fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
        [table],
        |_| Ok(()),
    )
    .is_ok()
}

fn is_regression(prev_status: &str, next_status: &str) -> bool {
    matches!(prev_status, "review" | "done")
        && matches!(next_status, "in_progress" | "ready" | "backlog" | "inbox")
}

fn is_verification_action(action: &str) -> bool {
    let lower = action.to_ascii_lowercase();
    lower.contains("verify")
        || lower.contains("verification")
        || lower.contains("pr_gate")
        || lower.contains("pr-gate")
        || lower.contains("policy.check")
        || lower.contains("test.run")
}

#[derive(Default)]
struct WorkbenchProjection {
    available: bool,
    tasks_total: u64,
    tasks_completed: u64,
    tasks_in_progress: u64,
    completed_task_ids: HashSet<String>,
    cycle_times_ms: Vec<u64>,
    rework_tasks: HashSet<String>,
    verification_total: u64,
    verification_passed: u64,
    session_to_task: HashMap<String, String>,
    warnings: Vec<String>,
}

fn read_workbench_projection(db_path: &Path, cutoff_ms: u64) -> WorkbenchProjection {
    let mut out = WorkbenchProjection::default();
    if !db_path.is_file() {
        return out;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = match Connection::open_with_flags(db_path, flags) {
        Ok(c) => c,
        Err(e) => {
            out.warnings
                .push(format!("Could not read workbench database: {e}"));
            return out;
        }
    };
    out.available = true;

    // 1. work_items snapshot
    if table_exists(&conn, "work_items") {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT id, COALESCE(status, ''), body FROM work_items WHERE COALESCE(deleted, 0) = 0",
        ) {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            }) {
                for row in rows.flatten() {
                    let (id, status_col, body_json) = row;
                    let status = status_col.trim().to_ascii_lowercase();
                    out.tasks_total = out.tasks_total.saturating_add(1);
                    if status == "done" {
                        out.tasks_completed = out.tasks_completed.saturating_add(1);
                        out.completed_task_ids.insert(id.clone());
                    } else if status == "in_progress" {
                        out.tasks_in_progress = out.tasks_in_progress.saturating_add(1);
                    }
                    // Fallback cycle time from body timestamps if work_events is absent.
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&body_json) {
                        if status == "done" {
                            let created = val
                                .get("created_at")
                                .and_then(|v| v.as_i64())
                                .map(normalize_ts_ms)
                                .or_else(|| {
                                    val.get("created_at")
                                        .and_then(|v| v.as_str())
                                        .and_then(parse_timestamp_ms)
                                });
                            let completed = val
                                .get("completed_at")
                                .or_else(|| val.get("updated_at"))
                                .and_then(|v| v.as_i64())
                                .map(normalize_ts_ms)
                                .or_else(|| {
                                    val.get("completed_at")
                                        .or_else(|| val.get("updated_at"))
                                        .and_then(|v| v.as_str())
                                        .and_then(parse_timestamp_ms)
                                });
                            if let (Some(c), Some(d)) = (created, completed) {
                                if d >= c && d >= cutoff_ms && !table_exists(&conn, "work_events") {
                                    out.cycle_times_ms.push(d - c);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. work_events lifecycle -> cycle time & status-regression rework
    if table_exists(&conn, "work_events") {
        let mut first_seen: HashMap<String, u64> = HashMap::new();
        let mut done_at: HashMap<String, u64> = HashMap::new();
        let mut last_status: HashMap<String, String> = HashMap::new();
        if let Ok(mut stmt) = conn
            .prepare("SELECT entity_id, kind, at, payload FROM work_events ORDER BY sequence ASC")
        {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                ))
            }) {
                for row in rows.flatten() {
                    let (entity_id, kind, at_raw, payload_str) = row;
                    let at_ms = normalize_ts_ms(at_raw);
                    first_seen.entry(entity_id.clone()).or_insert(at_ms);
                    let status = serde_json::from_str::<serde_json::Value>(&payload_str)
                        .ok()
                        .and_then(|v| {
                            v.get("status")
                                .or_else(|| v.get("item").and_then(|i| i.get("status")))
                                .and_then(|s| s.as_str())
                                .map(|s| s.trim().to_ascii_lowercase())
                        })
                        .or_else(|| {
                            if kind.contains("completed") || kind.contains("done") {
                                Some("done".to_string())
                            } else {
                                None
                            }
                        });
                    if let Some(next_status) = status {
                        if let Some(prev) = last_status.get(&entity_id) {
                            if is_regression(prev, &next_status) {
                                out.rework_tasks.insert(entity_id.clone());
                            }
                        }
                        if next_status == "done" {
                            done_at.insert(entity_id.clone(), at_ms);
                            out.completed_task_ids.insert(entity_id.clone());
                        }
                        last_status.insert(entity_id, next_status);
                    }
                }
            }
        }
        for (task_id, finished) in done_at {
            if finished < cutoff_ms {
                continue;
            }
            if let Some(&started) = first_seen.get(&task_id) {
                if finished >= started {
                    out.cycle_times_ms.push(finished - started);
                }
            }
        }
    }

    // 3. work_runs -> session_id to task_id correlation
    if table_exists(&conn, "work_runs") {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT task_id, session_id FROM work_runs WHERE task_id IS NOT NULL AND session_id IS NOT NULL",
        ) {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            }) {
                for (task_id, session_id) in rows.flatten() {
                    if !task_id.is_empty() && !session_id.is_empty() {
                        out.session_to_task.insert(session_id, task_id);
                    }
                }
            }
        }
    }

    // 4. verification_runs -> verification pass rate + failure-retry rework
    if table_exists(&conn, "verification_runs") {
        let mut saw_failed_task: HashSet<String> = HashSet::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT task_id, status, started_at, COALESCE(finished_at, started_at) FROM verification_runs ORDER BY started_at ASC",
        ) {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            }) {
                for (task_id, status_raw, started_at, finished_at) in rows.flatten() {
                    let ts_ms = parse_timestamp_ms(&finished_at)
                        .or_else(|| parse_timestamp_ms(&started_at))
                        .unwrap_or(0);
                    if cutoff_ms > 0 && ts_ms > 0 && ts_ms < cutoff_ms {
                        continue;
                    }
                    let status = status_raw.trim().to_ascii_lowercase();
                    if status.is_empty() || status == "running" || status == "pending" {
                        continue;
                    }
                    out.verification_total = out.verification_total.saturating_add(1);
                    let passed = matches!(status.as_str(), "passed" | "pass" | "ok" | "succeeded");
                    if passed {
                        out.verification_passed = out.verification_passed.saturating_add(1);
                        if saw_failed_task.contains(&task_id) {
                            out.rework_tasks.insert(task_id.clone());
                        }
                    } else {
                        saw_failed_task.insert(task_id.clone());
                    }
                }
            }
        }
    }

    out
}

/// Computes local solo delivery and agent-outcome analytics completely offline.
pub fn local_delivery_report(
    repo_path: &str,
    workbench_db_path: Option<&Path>,
    window_days: u32,
) -> Result<LocalDeliveryReport, CommandError> {
    let now_ms = now_unix_ms();
    let cutoff_ms = if window_days > 0 {
        now_ms.saturating_sub(u64::from(window_days).saturating_mul(86_400_000))
    } else {
        0
    };
    let since_ts = (cutoff_ms > 0).then(|| crate::ledger::ids::iso8601_utc(cutoff_ms));

    let mut sources = DeliverySourcesStatus::default();
    let mut warnings = Vec::new();

    // 1. Workbench local projection (offline SQLite)
    let fallback_wb = Path::new(repo_path).join(".devcouncil/workbench.sqlite");
    let effective_wb = workbench_db_path
        .filter(|p| p.is_file())
        .or_else(|| fallback_wb.is_file().then_some(fallback_wb.as_path()));
    let wb = match effective_wb {
        Some(path) => read_workbench_projection(path, cutoff_ms),
        None => WorkbenchProjection::default(),
    };
    sources.workbench = wb.available;
    warnings.extend(wb.warnings);

    let mut cycle_times_ms = wb.cycle_times_ms;
    let mut rework_tasks = wb.rework_tasks;
    let mut verification_total = wb.verification_total;
    let mut verification_passed = wb.verification_passed;

    // 2. Ledger events projection (offline SQLite)
    let mut agent_verif: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut ledger_failed_tasks: HashSet<String> = HashSet::new();
    let mut before_id: Option<i64> = None;
    for _page in 0..20 {
        let query = EventQuery {
            since_ts: since_ts.clone(),
            before: before_id,
            limit: 500,
            ..Default::default()
        };
        match query_readonly_page(repo_path, &query, 4 * 1024 * 1024) {
            Ok(Some(page)) => {
                sources.ledger = true;
                let count = page.events.len();
                for ev in &page.events {
                    if is_verification_action(&ev.action) || ev.verdict_json.is_some() {
                        verification_total = verification_total.saturating_add(1);
                        let passed = ev.outcome == "ok";
                        if passed {
                            verification_passed = verification_passed.saturating_add(1);
                            if let Some(ref tid) = ev.task_id {
                                if ledger_failed_tasks.contains(tid) {
                                    rework_tasks.insert(tid.clone());
                                }
                            }
                        } else if let Some(ref tid) = ev.task_id {
                            ledger_failed_tasks.insert(tid.clone());
                        }
                        if ev.actor_kind == "agent" {
                            let kind = ev
                                .actor_id
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("agent")
                                .to_string();
                            let entry = agent_verif.entry(kind).or_insert((0, 0));
                            entry.1 = entry.1.saturating_add(1);
                            if passed {
                                entry.0 = entry.0.saturating_add(1);
                            }
                        }
                    }
                }
                if !page.more || count == 0 {
                    break;
                }
                before_id = page.events.last().map(|e| e.id);
            }
            Ok(None) => break,
            Err(e) => {
                warnings.push(format!("Could not read local ledger: {e}"));
                break;
            }
        }
    }

    // 3. PR timing history from ledger.sqlite
    let mut pr_review_latencies_ms: Vec<u64> = Vec::new();
    let mut pr_merge_latencies_ms: Vec<u64> = Vec::new();
    let mut pr_merged_count: u64 = 0;
    let mut pr_sample_count: u64 = 0;
    match get_pr_timing_history(repo_path, Some(500)) {
        Ok(prs) => {
            if !prs.is_empty() {
                sources.pr_history = true;
            }
            for pr in prs {
                let created = parse_timestamp_ms(&pr.created_at);
                let first_review = parse_timestamp_ms(&pr.first_review_at);
                let merged = parse_timestamp_ms(&pr.merged_at);
                let updated = parse_timestamp_ms(&pr.updated_at);
                let ref_ts = merged.or(updated).or(created).unwrap_or(0);
                if cutoff_ms > 0 && ref_ts > 0 && ref_ts < cutoff_ms {
                    continue;
                }
                pr_sample_count = pr_sample_count.saturating_add(1);
                if let (Some(c), Some(r)) = (created, first_review) {
                    if r >= c {
                        pr_review_latencies_ms.push(r - c);
                    }
                }
                if let (Some(c), Some(m)) = (created, merged) {
                    if m >= c {
                        pr_merge_latencies_ms.push(m - c);
                    }
                }
                if merged.is_some() || pr.state.eq_ignore_ascii_case("merged") {
                    pr_merged_count = pr_merged_count.saturating_add(1);
                }
            }
        }
        Err(_) => {
            // Fresh repository without ledger yet; leave pr_history = false.
        }
    }

    // 4. Local spend records correlated with outcomes
    let mut total_spend_nano_usd: u64 = 0;
    let mut agent_spend: BTreeMap<String, (u64, HashSet<String>)> = BTreeMap::new();
    match crate::insights::spend::spend_summary(repo_path) {
        Ok(spend) => {
            sources.spend = !spend.sessions.is_empty() || spend.month_cost_nano_usd > 0;
            for sess in &spend.sessions {
                total_spend_nano_usd = total_spend_nano_usd.saturating_add(sess.cost_nano_usd);
                let key = if sess.agent_kind.trim().is_empty() {
                    "unknown".to_string()
                } else {
                    sess.agent_kind.trim().to_ascii_lowercase()
                };
                let entry = agent_spend
                    .entry(key)
                    .or_insert_with(|| (0, HashSet::new()));
                entry.0 = entry.0.saturating_add(sess.cost_nano_usd);
                if let Some(tid) = wb.session_to_task.get(&sess.session_id) {
                    if wb.completed_task_ids.contains(tid) {
                        entry.1.insert(tid.clone());
                    }
                }
            }
            if total_spend_nano_usd == 0 && spend.month_cost_nano_usd > 0 {
                total_spend_nano_usd = spend.month_cost_nano_usd;
            }
        }
        Err(_) => {
            // Spend unavailable for this repo; keep zero spend without failing.
        }
    }

    let total_spend_usd = round4(total_spend_nano_usd as f64 / NANO_USD_PER_USD);
    let cost_per_completed_task_usd =
        (wb.tasks_completed > 0).then(|| round4(total_spend_usd / wb.tasks_completed as f64));
    let cost_per_merged_pr_usd =
        (pr_merged_count > 0).then(|| round4(total_spend_usd / pr_merged_count as f64));

    let mut all_agents: HashSet<String> = HashSet::new();
    all_agents.extend(agent_spend.keys().cloned());
    all_agents.extend(agent_verif.keys().cloned());
    let mut agent_keys: Vec<String> = all_agents.into_iter().collect();
    agent_keys.sort();

    let agent_outcomes: Vec<AgentOutcomeRow> = agent_keys
        .into_iter()
        .map(|agent_kind| {
            let (spend_nano, completed_set) = agent_spend
                .get(&agent_kind)
                .map(|(s, t)| (*s, t.len() as u64))
                .unwrap_or((0, 0));
            let (v_pass, v_tot) = agent_verif.get(&agent_kind).copied().unwrap_or((0, 0));
            let spend_usd = round4(spend_nano as f64 / NANO_USD_PER_USD);
            let outcomes = completed_set.max(v_pass);
            AgentOutcomeRow {
                agent_kind,
                completed_tasks: completed_set,
                verification_passed: v_pass,
                verification_total: v_tot,
                spend_usd,
                spend_nano_usd: spend_nano,
                cost_per_outcome_usd: (outcomes > 0).then(|| round4(spend_usd / outcomes as f64)),
            }
        })
        .collect();

    let verification_pass_rate = (verification_total > 0)
        .then(|| round4(verification_passed as f64 / verification_total as f64));
    let rework_task_count = rework_tasks.len() as u64;
    let rework_denom = wb
        .tasks_total
        .max(wb.tasks_completed)
        .max(rework_task_count);
    let rework_rate =
        (rework_denom > 0).then(|| round4(rework_task_count as f64 / rework_denom as f64));

    let cycle_time_sample_count = cycle_times_ms.len() as u64;
    let cycle_time_median_hours = percentile_hours(&mut cycle_times_ms, 0.50);
    let cycle_time_p90_hours = percentile_hours(&mut cycle_times_ms, 0.90);
    let pr_review_latency_median_hours = percentile_hours(&mut pr_review_latencies_ms, 0.50);
    let pr_merge_latency_median_hours = percentile_hours(&mut pr_merge_latencies_ms, 0.50);

    Ok(LocalDeliveryReport {
        repo_path: repo_path.to_string(),
        generated_at: crate::ledger::ids::iso8601_utc(now_ms),
        offline: true,
        metrics: DeliveryMetrics {
            window_days,
            tasks_total: wb.tasks_total,
            tasks_completed: wb.tasks_completed,
            tasks_in_progress: wb.tasks_in_progress,
            cycle_time_median_hours,
            cycle_time_p90_hours,
            cycle_time_sample_count,
            pr_merged_count,
            pr_review_latency_median_hours,
            pr_merge_latency_median_hours,
            pr_sample_count,
            verification_total,
            verification_passed,
            verification_pass_rate,
            rework_task_count,
            rework_rate,
            total_spend_usd,
            total_spend_nano_usd,
            cost_per_completed_task_usd,
            cost_per_merged_pr_usd,
            agent_outcomes,
        },
        sources_available: sources,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::{record_pr_timing_snapshots, PrTimingRecord};
    use tempfile::TempDir;

    #[test]
    fn offline_solo_projection_computes_cycle_time_pr_latency_verdicts_and_rework() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join(".devcouncil")).unwrap();
        let wb_path = repo.join(".devcouncil/workbench.sqlite");

        // Seed minimal workbench tables matching dc-store schema.
        let conn = Connection::open(&wb_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE work_items (
                id TEXT PRIMARY KEY,
                status TEXT,
                deleted INTEGER DEFAULT 0,
                body TEXT NOT NULL
            );
            CREATE TABLE work_events (
                sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                kind TEXT NOT NULL,
                entity_id TEXT NOT NULL,
                revision INTEGER NOT NULL,
                at INTEGER NOT NULL,
                payload TEXT NOT NULL
            );
            CREATE TABLE work_runs (
                id TEXT PRIMARY KEY,
                task_id TEXT,
                session_id TEXT
            );
            CREATE TABLE verification_runs (
                id TEXT PRIMARY KEY,
                task_id TEXT NOT NULL,
                status TEXT NOT NULL,
                started_at TEXT NOT NULL,
                finished_at TEXT
            );
            "#,
        )
        .unwrap();

        let now_ms = now_unix_ms() as i64;
        let hour_ms = 3_600_000_i64;
        conn.execute(
            "INSERT INTO work_items (id, status, deleted, body) VALUES ('t1', 'done', 0, '{}'), ('t2', 'done', 0, '{}'), ('t3', 'in_progress', 0, '{}')",
            [],
        )
        .unwrap();
        // t1: 2h cycle time, no rework
        conn.execute(
            "INSERT INTO work_events (kind, entity_id, revision, at, payload) VALUES ('item.created', 't1', 1, ?1, '{\"status\":\"ready\"}')",
            [now_ms - 4 * hour_ms],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO work_events (kind, entity_id, revision, at, payload) VALUES ('item.updated', 't1', 2, ?1, '{\"status\":\"done\"}')",
            [now_ms - 2 * hour_ms],
        )
        .unwrap();
        // t2: 6h cycle time, regressed review -> in_progress -> done (rework!)
        conn.execute(
            "INSERT INTO work_events (kind, entity_id, revision, at, payload) VALUES ('item.created', 't2', 1, ?1, '{\"status\":\"ready\"}')",
            [now_ms - 7 * hour_ms],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO work_events (kind, entity_id, revision, at, payload) VALUES ('item.updated', 't2', 2, ?1, '{\"status\":\"review\"}')",
            [now_ms - 5 * hour_ms],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO work_events (kind, entity_id, revision, at, payload) VALUES ('item.updated', 't2', 3, ?1, '{\"status\":\"in_progress\"}')",
            [now_ms - 4 * hour_ms],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO work_events (kind, entity_id, revision, at, payload) VALUES ('item.updated', 't2', 4, ?1, '{\"status\":\"done\"}')",
            [now_ms - hour_ms],
        )
        .unwrap();

        let started_iso = crate::ledger::ids::iso8601_utc((now_ms - 3 * hour_ms) as u64);
        let finished_iso = crate::ledger::ids::iso8601_utc((now_ms - 2 * hour_ms) as u64);
        conn.execute(
            "INSERT INTO verification_runs (id, task_id, status, started_at, finished_at) VALUES ('v1', 't1', 'passed', ?1, ?2), ('v2', 't2', 'failed', ?1, ?2), ('v3', 't2', 'passed', ?2, ?2)",
            [&started_iso, &finished_iso],
        )
        .unwrap();
        drop(conn);

        // Seed PR timing history in ledger.sqlite.
        let pr_created = crate::ledger::ids::iso8601_utc((now_ms - 10 * hour_ms) as u64);
        let pr_reviewed = crate::ledger::ids::iso8601_utc((now_ms - 8 * hour_ms) as u64);
        let pr_merged = crate::ledger::ids::iso8601_utc((now_ms - 2 * hour_ms) as u64);
        record_pr_timing_snapshots(
            repo.to_str().unwrap(),
            &[PrTimingRecord {
                pr_number: 42,
                state: "MERGED".into(),
                is_draft: false,
                created_at: pr_created,
                first_review_at: pr_reviewed,
                closed_at: pr_merged.clone(),
                merged_at: pr_merged.clone(),
                updated_at: pr_merged,
            }],
        )
        .unwrap();

        let report = local_delivery_report(repo.to_str().unwrap(), Some(&wb_path), 30).unwrap();
        assert!(report.offline);
        assert!(report.sources_available.workbench);
        assert!(report.sources_available.pr_history);
        assert_eq!(report.metrics.tasks_total, 3);
        assert_eq!(report.metrics.tasks_completed, 2);
        assert_eq!(report.metrics.tasks_in_progress, 1);
        assert_eq!(report.metrics.cycle_time_sample_count, 2);
        assert_eq!(report.metrics.cycle_time_median_hours, Some(4.0));
        assert_eq!(report.metrics.pr_merged_count, 1);
        assert_eq!(report.metrics.pr_review_latency_median_hours, Some(2.0));
        assert_eq!(report.metrics.pr_merge_latency_median_hours, Some(8.0));
        assert_eq!(report.metrics.verification_total, 3);
        assert_eq!(report.metrics.verification_passed, 2);
        assert_eq!(report.metrics.rework_task_count, 1);
        assert!(report.metrics.rework_rate.unwrap() > 0.3);
    }
}
