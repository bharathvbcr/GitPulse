//! Local-first delivery and coding-agent outcome analytics engine.
//!
//! Computes task cycle time, weekly throughput, backlog burnup, historical
//! pull request review/merge latency, first-pass verification pass rate,
//! rework rate, and cost per completed outcome directly from local SQLite
//! stores (`workbench.sqlite`, `ledger.sqlite`, and local spend records) with
//! zero required network calls or cloud accounts.

use crate::insights::spend::{effective_config_dir, spend_summary_in_dir};
use crate::ipc_error::CommandError;
use crate::ledger::{ledger_path, query_readonly_page, read_pr_history_readonly, EventQuery};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

const DEFAULT_WINDOW_DAYS: u32 = 30;
const MIN_WINDOW_DAYS: u32 = 7;
const MAX_WINDOW_DAYS: u32 = 365;
const LEDGER_PAGE_SIZE: u32 = 1000;
const MAX_LEDGER_PAGES: usize = 200;
const NANO_PER_USD: f64 = 1_000_000_000.0;
const MS_PER_HOUR: f64 = 3_600_000.0;
const MS_PER_HOUR_I64: i64 = 3_600_000;
const MS_PER_DAY_I64: i64 = 86_400_000;

pub(crate) fn now_utc_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0))
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m as u32, d as u32)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

pub(crate) fn format_rfc3339_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    let ss = sod % 60;
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

fn format_ymd_from_days(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

fn format_ym_from_days(days: i64) -> String {
    let (y, m, _d) = civil_from_days(days);
    format!("{y:04}-{m:02}")
}

fn parse_rfc3339_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 10 {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let m: u32 = s.get(5..7)?.parse().ok()?;
    let d: u32 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let days = days_from_civil(y, m, d);
    if s.len() == 10 {
        return Some(days * MS_PER_DAY_I64);
    }
    let hh: i64 = s.get(11..13)?.parse().ok()?;
    let mm: i64 = s.get(14..16)?.parse().ok()?;
    let ss: i64 = s.get(17..19)?.parse().ok()?;
    let mut rest = s.get(19..).unwrap_or("");
    let mut sub_ms: i64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits_len = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        let frac = &after_dot[..digits_len];
        if !frac.is_empty() {
            let mut padded = frac.chars().take(3).collect::<String>();
            while padded.len() < 3 {
                padded.push('0');
            }
            sub_ms = padded.parse::<i64>().unwrap_or(0);
        }
        rest = &after_dot[digits_len..];
    }
    let mut offset_secs: i64 = 0;
    if let Some(sign) = rest.as_bytes().first().copied() {
        if sign == b'+' || sign == b'-' {
            let oh: i64 = rest.get(1..3).and_then(|v| v.parse().ok()).unwrap_or(0);
            let om: i64 = rest
                .get(4..6)
                .or_else(|| rest.get(3..5))
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let mag = oh * 3600 + om * 60;
            offset_secs = if sign == b'+' { mag } else { -mag };
        }
    }
    let total_secs = days * 86_400 + hh * 3600 + mm * 60 + ss - offset_secs;
    Some(total_secs * 1000 + sub_ms)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DurationBuckets {
    pub lt_1h: u64,
    pub h1_to_4h: u64,
    pub h4_to_24h: u64,
    pub d1_to_3d: u64,
    pub d3_to_7d: u64,
    pub gt_7d: u64,
}

impl DurationBuckets {
    pub fn record_hours(&mut self, hours: f64) {
        if !hours.is_finite() || hours < 0.0 {
            return;
        }
        if hours < 1.0 {
            self.lt_1h = self.lt_1h.saturating_add(1);
        } else if hours < 4.0 {
            self.h1_to_4h = self.h1_to_4h.saturating_add(1);
        } else if hours < 24.0 {
            self.h4_to_24h = self.h4_to_24h.saturating_add(1);
        } else if hours < 72.0 {
            self.d1_to_3d = self.d1_to_3d.saturating_add(1);
        } else if hours < 168.0 {
            self.d3_to_7d = self.d3_to_7d.saturating_add(1);
        } else {
            self.gt_7d = self.gt_7d.saturating_add(1);
        }
    }

    pub fn add_assign(&mut self, other: &Self) {
        self.lt_1h = self.lt_1h.saturating_add(other.lt_1h);
        self.h1_to_4h = self.h1_to_4h.saturating_add(other.h1_to_4h);
        self.h4_to_24h = self.h4_to_24h.saturating_add(other.h4_to_24h);
        self.d1_to_3d = self.d1_to_3d.saturating_add(other.d1_to_3d);
        self.d3_to_7d = self.d3_to_7d.saturating_add(other.d3_to_7d);
        self.gt_7d = self.gt_7d.saturating_add(other.gt_7d);
    }

    pub fn total(&self) -> u64 {
        self.lt_1h
            .saturating_add(self.h1_to_4h)
            .saturating_add(self.h4_to_24h)
            .saturating_add(self.d1_to_3d)
            .saturating_add(self.d3_to_7d)
            .saturating_add(self.gt_7d)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeeklyTaskBucket {
    pub week_start: String,
    pub created: u64,
    pub completed: u64,
    pub cumulative_created: u64,
    pub cumulative_completed: u64,
    pub open_backlog: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskDeliveryMetrics {
    pub completed_count: u64,
    pub open_count: u64,
    pub cycle_time_sample_count: u64,
    pub median_cycle_time_hours: Option<f64>,
    pub p90_cycle_time_hours: Option<f64>,
    pub cycle_time_buckets: DurationBuckets,
    pub weekly_throughput: Vec<WeeklyTaskBucket>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeeklyPrBucket {
    pub week_start: String,
    pub merged: u64,
    pub closed_unmerged: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrDeliveryMetrics {
    pub merged_count: u64,
    pub closed_unmerged_count: u64,
    pub open_count: u64,
    pub review_sample_count: u64,
    pub merge_sample_count: u64,
    pub median_time_to_first_review_hours: Option<f64>,
    pub p90_time_to_first_review_hours: Option<f64>,
    pub median_time_to_merge_hours: Option<f64>,
    pub p90_time_to_merge_hours: Option<f64>,
    pub review_buckets: DurationBuckets,
    pub merge_buckets: DurationBuckets,
    pub weekly_merged: Vec<WeeklyPrBucket>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActorOutcomeBreakdown {
    pub actor_kind: String,
    pub completed_tasks: u64,
    pub median_cycle_time_hours: Option<f64>,
    pub verified_tasks: u64,
    pub first_pass_verified_tasks: u64,
    pub first_pass_verification_rate_pct: Option<f64>,
    pub rework_evaluated_tasks: u64,
    pub rework_tasks: u64,
    pub rework_rate_pct: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutcomeMetrics {
    pub verified_tasks: u64,
    pub first_pass_verified_tasks: u64,
    pub first_pass_verification_rate_pct: Option<f64>,
    pub rework_evaluated_tasks: u64,
    pub reopened_tasks: u64,
    pub repeated_run_tasks: u64,
    pub rework_tasks: u64,
    pub rework_rate_pct: Option<f64>,
    pub by_actor: Vec<ActorOutcomeBreakdown>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentEfficiencyRow {
    pub agent_kind: String,
    pub completed_tasks: u64,
    pub verified_tasks: u64,
    pub first_pass_rate_pct: Option<f64>,
    pub rework_rate_pct: Option<f64>,
    pub total_cost_usd: f64,
    pub total_cost_nano_usd: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_tokens: u64,
    pub cost_per_completed_task_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostEfficiencyMetrics {
    pub total_cost_usd: f64,
    pub total_cost_nano_usd: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_tokens: u64,
    pub cost_per_completed_task_usd: Option<f64>,
    pub tokens_per_completed_task: Option<u64>,
    pub cost_per_merged_pr_usd: Option<f64>,
    pub tokens_per_merged_pr: Option<u64>,
    pub by_agent: Vec<AgentEfficiencyRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryCompleteness {
    pub workbench_available: bool,
    pub ledger_available: bool,
    pub pr_history_available: bool,
    pub spend_available: bool,
    pub truncated: bool,
    pub caveats: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalDeliveryReport {
    pub window_days: u32,
    pub window_start_utc: String,
    pub window_end_utc: String,
    pub actor_filter: String,
    pub repo_paths: Vec<String>,
    pub measured_at_utc: String,
    pub tasks: TaskDeliveryMetrics,
    pub pull_requests: PrDeliveryMetrics,
    pub outcomes: OutcomeMetrics,
    pub efficiency: CostEfficiencyMetrics,
    pub completeness: DeliveryCompleteness,
}

#[derive(Debug, Clone)]
struct TaskFact {
    id: String,
    status: String,
    created_ms: Option<i64>,
    started_ms: Option<i64>,
    completed_ms: Option<i64>,
    reopened: bool,
    run_count: u64,
    actor_kind: String, // "agent" | "human"
    agent_kind: Option<String>,
    first_verification_passed: Option<bool>,
}

fn normalize_actor_filter(raw: Option<&str>) -> String {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("human") => "human".to_string(),
        Some("agent") => "agent".to_string(),
        _ => "all".to_string(),
    }
}

fn parse_epoch_ms(raw: i64) -> Option<i64> {
    if raw <= 0 {
        return None;
    }
    if raw < 1_000_000_000_000 {
        Some(raw.saturating_mul(1000))
    } else {
        Some(raw)
    }
}

fn parse_timestamp_ms(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(num) = trimmed.parse::<i64>() {
        return parse_epoch_ms(num);
    }
    parse_rfc3339_ms(trimmed)
}

fn json_timestamp_ms(val: &serde_json::Value) -> Option<i64> {
    if let Some(n) = val.as_i64() {
        return parse_epoch_ms(n);
    }
    if let Some(s) = val.as_str() {
        return parse_timestamp_ms(s);
    }
    None
}

fn monday_days(ts_ms: i64) -> i64 {
    let days = ts_ms.div_euclid(MS_PER_DAY_I64);
    // 1970-01-01 was Thursday (index 3 when Monday = 0)
    let weekday_from_monday = (days + 3).rem_euclid(7);
    days - weekday_from_monday
}

fn week_start_label(ts_ms: i64) -> String {
    format_ymd_from_days(monday_days(ts_ms))
}

fn build_week_keys(start_ms: i64, end_ms: i64) -> Vec<String> {
    let start_monday = monday_days(start_ms);
    let end_monday = monday_days(end_ms);
    let mut keys = Vec::new();
    let mut cursor = start_monday;
    while cursor <= end_monday && keys.len() < 60 {
        keys.push(format_ymd_from_days(cursor));
        cursor += 7;
    }
    keys
}

fn percentile(sorted: &[f64], p: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    if sorted.len() == 1 {
        return Some(round2(sorted[0]));
    }
    let rank = p.clamp(0.0, 1.0) * ((sorted.len() - 1) as f64);
    let lo = rank.floor() as usize;
    let hi = rank.ceil() as usize;
    let frac = rank - (lo as f64);
    let val = if lo == hi {
        sorted[lo]
    } else {
        sorted[lo] + (sorted[hi] - sorted[lo]) * frac
    };
    Some(round2(val))
}

fn round2(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    (v * 100.0).round() / 100.0
}

fn pct(numerator: u64, denominator: u64) -> Option<f64> {
    if denominator == 0 {
        return None;
    }
    Some(round2((numerator as f64) * 100.0 / (denominator as f64)))
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1",
        [name],
        |_| Ok(true),
    )
    .unwrap_or(false)
}

fn canonicalize_path_string(p: &str) -> String {
    let trimmed = p.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    std::fs::canonicalize(trimmed)
        .map(|c| c.to_string_lossy().into_owned())
        .unwrap_or_else(|_| trimmed.to_string())
}

fn normalize_status(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace('-', "_")
}

fn is_done_status(status: &str) -> bool {
    matches!(status, "done" | "completed" | "closed")
}

fn is_active_status(status: &str) -> bool {
    matches!(status, "in_progress" | "in progress" | "active" | "running")
}

fn is_passed_verdict(raw: &str) -> Option<bool> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if matches!(
        lower.as_str(),
        "pass" | "passed" | "ok" | "succeeded" | "success" | "verified"
    ) {
        return Some(true);
    }
    if matches!(
        lower.as_str(),
        "fail" | "failed" | "error" | "blocked" | "rejected"
    ) {
        return Some(false);
    }
    None
}

fn normalize_agent_label(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return "agent".to_string();
    }
    if lower.contains("claude") {
        "claude".to_string()
    } else if lower.contains("codex") {
        "codex".to_string()
    } else if lower.contains("manvi") {
        "manvi".to_string()
    } else if lower.contains("agy") || lower.contains("antigravity") {
        "antigravity".to_string()
    } else if lower.contains("cursor") {
        "cursor".to_string()
    } else if lower.contains("grok") {
        "grok".to_string()
    } else {
        lower
    }
}

fn read_workbench_tasks(
    workbench_path: &Path,
    repo_filter: &HashSet<String>,
) -> Result<Vec<TaskFact>, String> {
    let conn = Connection::open_with_flags(
        workbench_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("Could not open workbench store: {e}"))?;

    if !table_exists(&conn, "work_items") {
        return Ok(Vec::new());
    }

    // Build repository id -> canonical path/identity map when filtering by repo.
    let mut allowed_repo_ids: Option<HashSet<String>> = None;
    if !repo_filter.is_empty() && table_exists(&conn, "work_repositories") {
        let mut matched = HashSet::new();
        if let Ok(mut stmt) = conn.prepare("SELECT id, body, identity_key FROM work_repositories") {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            }) {
                for row in rows.flatten() {
                    let (id, body, identity_key) = row;
                    let mut candidates = Vec::new();
                    if let Some(ik) = identity_key {
                        candidates.push(canonicalize_path_string(&ik));
                        candidates.push(ik);
                    }
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) {
                        for key in ["path", "root_path", "repo_path", "identity_key"] {
                            if let Some(s) = v.get(key).and_then(|x| x.as_str()) {
                                candidates.push(canonicalize_path_string(s));
                                candidates.push(s.to_string());
                            }
                        }
                    }
                    if candidates.iter().any(|c| repo_filter.contains(c)) {
                        matched.insert(id);
                    }
                }
            }
        }
        allowed_repo_ids = Some(matched);
    }

    let mut tasks: HashMap<String, TaskFact> = HashMap::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT id, status, body, primary_repository_id FROM work_items WHERE deleted = 0",
            )
            .map_err(|e| format!("Could not query work_items: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })
            .map_err(|e| format!("Could not read work_items: {e}"))?;

        for row in rows.flatten() {
            let (id, status_col, body_str, primary_repo_id) = row;
            if let Some(ref allowed) = allowed_repo_ids {
                if let Some(ref repo_id) = primary_repo_id {
                    if !allowed.contains(repo_id) {
                        continue;
                    }
                } else {
                    continue;
                }
            }
            let body: serde_json::Value =
                serde_json::from_str(&body_str).unwrap_or(serde_json::Value::Null);
            let status = normalize_status(
                status_col
                    .as_deref()
                    .or_else(|| body.get("status").and_then(|v| v.as_str()))
                    .unwrap_or("backlog"),
            );
            let created_ms = body
                .get("created_at")
                .or_else(|| body.get("createdAt"))
                .and_then(json_timestamp_ms);
            let updated_ms = body
                .get("updated_at")
                .or_else(|| body.get("updatedAt"))
                .and_then(json_timestamp_ms);
            let completed_ms = body
                .get("completed_at")
                .or_else(|| body.get("completedAt"))
                .and_then(json_timestamp_ms)
                .or_else(|| {
                    if is_done_status(&status) {
                        updated_ms
                    } else {
                        None
                    }
                });
            let actor_hint = body
                .get("actor_kind")
                .or_else(|| body.get("owner_kind"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_ascii_lowercase());
            let actor_kind = if actor_hint.as_deref() == Some("agent") {
                "agent".to_string()
            } else {
                "human".to_string()
            };

            tasks.insert(
                id.clone(),
                TaskFact {
                    id,
                    status,
                    created_ms,
                    started_ms: None,
                    completed_ms,
                    reopened: false,
                    run_count: 0,
                    actor_kind,
                    agent_kind: None,
                    first_verification_passed: None,
                },
            );
        }
    }

    if tasks.is_empty() {
        return Ok(Vec::new());
    }

    // Scan append-only work_events to reconstruct status transitions, cycle times, and reopens.
    if table_exists(&conn, "work_events") {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT entity_id, kind, at, payload FROM work_events ORDER BY entity_id, sequence ASC",
        ) {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                ))
            }) {
                let mut prev_status: HashMap<String, String> = HashMap::new();
                for row in rows.flatten() {
                    let (entity_id, kind, at_raw, payload_str) = row;
                    let Some(task) = tasks.get_mut(&entity_id) else {
                        continue;
                    };
                    let Some(at_ms) = parse_epoch_ms(at_raw) else {
                        continue;
                    };
                    let payload: serde_json::Value =
                        serde_json::from_str(&payload_str).unwrap_or(serde_json::Value::Null);
                    let kind_lower = kind.to_ascii_lowercase();

                    if task.created_ms.is_none()
                        || (kind_lower.contains("create")
                            && task.created_ms.is_some_and(|c| at_ms < c))
                    {
                        task.created_ms = Some(at_ms);
                    }

                    let new_status = payload
                        .get("status")
                        .or_else(|| payload.get("to_status"))
                        .or_else(|| payload.get("to"))
                        .or_else(|| payload.get("item").and_then(|i| i.get("status")))
                        .and_then(|v| v.as_str())
                        .map(normalize_status);

                    if let Some(next_status) = new_status {
                        if let Some(previous) = prev_status.get(&entity_id) {
                            let was_done_or_review =
                                is_done_status(previous) || previous == "review";
                            let moved_back =
                                matches!(next_status.as_str(), "in_progress" | "ready" | "backlog");
                            if was_done_or_review && moved_back {
                                task.reopened = true;
                            }
                        }
                        if is_active_status(&next_status) && task.started_ms.is_none() {
                            task.started_ms = Some(at_ms);
                        }
                        if is_done_status(&next_status) {
                            task.completed_ms = Some(at_ms);
                        }
                        prev_status.insert(entity_id.clone(), next_status);
                    } else if kind_lower.contains("reopen") {
                        task.reopened = true;
                    } else if kind_lower.contains("complete") {
                        task.completed_ms = Some(at_ms);
                    }
                }
            }
        }
    }

    // Scan work_runs to attribute agent runs and detect repeated-run rework.
    if table_exists(&conn, "work_runs") {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT task_id, state, created_at, body FROM work_runs WHERE task_id IS NOT NULL ORDER BY created_at ASC",
        ) {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, String>(3)?,
                ))
            }) {
                for row in rows.flatten() {
                    let (task_id, _state, created_at, body_str) = row;
                    let Some(task) = tasks.get_mut(&task_id) else {
                        continue;
                    };
                    task.run_count = task.run_count.saturating_add(1);
                    task.actor_kind = "agent".to_string();
                    if let Some(ms) = created_at.and_then(parse_epoch_ms) {
                        if task.started_ms.is_none() || task.started_ms.is_some_and(|s| ms < s) {
                            task.started_ms = Some(ms);
                        }
                    }
                    if task.agent_kind.is_none() {
                        if let Ok(body) = serde_json::from_str::<serde_json::Value>(&body_str) {
                            let agent = body
                                .get("agent_kind")
                                .or_else(|| body.get("agent"))
                                .or_else(|| body.get("provider"))
                                .or_else(|| body.get("harness"))
                                .and_then(|v| v.as_str());
                            if let Some(a) = agent {
                                task.agent_kind = Some(normalize_agent_label(a));
                            }
                        }
                    }
                }
            }
        }
    }

    // Scan verification_runs (ordered by started_at ASC) to compute first-pass verification rate.
    if table_exists(&conn, "verification_runs") {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT task_id, status, started_at FROM verification_runs ORDER BY started_at ASC",
        ) {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            }) {
                for row in rows.flatten() {
                    let (task_id, status, _started_at) = row;
                    let Some(task) = tasks.get_mut(&task_id) else {
                        continue;
                    };
                    if task.first_verification_passed.is_none() {
                        if let Some(passed) = is_passed_verdict(&status) {
                            task.first_verification_passed = Some(passed);
                        }
                    }
                }
            }
        }
    }

    Ok(tasks.into_values().collect())
}

/// Computes local delivery and agent-outcome metrics completely offline from
/// `workbench.sqlite`, `ledger.sqlite`, and local spend records.
pub fn local_delivery_report(
    repo_paths: &[String],
    window_days: Option<u32>,
    actor_filter: Option<&str>,
) -> Result<LocalDeliveryReport, CommandError> {
    let wb_path = crate::workbench::intake::default_profile_path().ok();
    let cfg_dir = effective_config_dir();
    local_delivery_report_with_paths(
        repo_paths,
        window_days,
        actor_filter,
        wb_path.as_deref(),
        cfg_dir.as_deref(),
        None,
    )
}

pub fn local_delivery_report_with_paths(
    repo_paths: &[String],
    window_days: Option<u32>,
    actor_filter: Option<&str>,
    workbench_path: Option<&Path>,
    config_dir: Option<&Path>,
    now_override_ms: Option<i64>,
) -> Result<LocalDeliveryReport, CommandError> {
    let window = window_days
        .unwrap_or(DEFAULT_WINDOW_DAYS)
        .clamp(MIN_WINDOW_DAYS, MAX_WINDOW_DAYS);
    let actor = normalize_actor_filter(actor_filter);
    let end_ms = now_override_ms.unwrap_or_else(now_utc_ms);
    let start_ms = end_ms - i64::from(window) * MS_PER_DAY_I64;
    let window_start_utc = format_rfc3339_utc(start_ms);
    let window_end_utc = format_rfc3339_utc(end_ms);

    let canonical_repos: Vec<String> = repo_paths
        .iter()
        .map(|p| canonicalize_path_string(p))
        .filter(|p| !p.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let repo_filter: HashSet<String> = canonical_repos.iter().cloned().collect();

    let mut caveats: Vec<String> = Vec::new();
    let mut truncated = false;

    // 1. Read local workbench tasks.
    let (workbench_available, mut task_facts) = match workbench_path {
        Some(path) if path.exists() => match read_workbench_tasks(path, &repo_filter) {
            Ok(facts) => (true, facts),
            Err(err) => {
                caveats.push(format!("Task store could not be read: {err}"));
                (false, Vec::new())
            }
        },
        _ => {
            caveats.push(
                "Local task store (workbench.sqlite) was not found; task cycle time and rework metrics are unmeasured."
                    .to_string(),
            );
            (false, Vec::new())
        }
    };

    // 2. Supplement task facts with local ledger events (verification verdicts & actor attribution).
    let mut ledger_available = false;
    let mut pr_records = Vec::new();
    let mut task_map: HashMap<String, usize> = task_facts
        .iter()
        .enumerate()
        .map(|(idx, t)| (t.id.clone(), idx))
        .collect();

    for repo in &canonical_repos {
        let lp = ledger_path(repo);
        if !lp.exists() {
            continue;
        }
        ledger_available = true;

        // Read persisted PR history.
        if let Ok(history) = read_pr_history_readonly(repo) {
            pr_records.extend(history);
        }

        // Read ledger events in the window for verification verdicts and agent attribution.
        let mut cursor: Option<i64> = None;
        let mut pages = 0usize;
        let since_ts = window_start_utc.clone();
        loop {
            pages += 1;
            if pages > MAX_LEDGER_PAGES {
                truncated = true;
                caveats.push(
                    "Ledger event scan reached its page cap; older verification events in the window may be omitted."
                        .to_string(),
                );
                break;
            }
            let query = EventQuery {
                since_ts: Some(since_ts.clone()),
                limit: LEDGER_PAGE_SIZE,
                before: cursor,
                descending: true,
                ..Default::default()
            };
            let Ok(Some(page)) = query_readonly_page(repo, &query, 4 * 1024 * 1024) else {
                break;
            };
            if page.events.is_empty() {
                break;
            }
            let mut min_id = i64::MAX;
            for ev in &page.events {
                if ev.id < min_id {
                    min_id = ev.id;
                }
                let Some(ref task_id) = ev.task_id else {
                    continue;
                };
                if let Some(&idx) = task_map.get(task_id) {
                    let task = &mut task_facts[idx];
                    if ev.actor_kind == "agent" {
                        task.actor_kind = "agent".to_string();
                        if task.agent_kind.is_none() {
                            if let Some(ref aid) = ev.actor_id {
                                task.agent_kind = Some(normalize_agent_label(aid));
                            }
                        }
                    }
                    let is_verify_event = ev.verdict_json.is_some()
                        || ev.action.contains("verify")
                        || ev.action.contains("verification");
                    if is_verify_event && task.first_verification_passed.is_none() {
                        let passed = ev
                            .verdict_json
                            .as_deref()
                            .and_then(|vj| serde_json::from_str::<serde_json::Value>(vj).ok())
                            .and_then(|v| {
                                v.get("passed").and_then(|b| b.as_bool()).or_else(|| {
                                    v.get("status")
                                        .and_then(|s| s.as_str())
                                        .and_then(is_passed_verdict)
                                })
                            })
                            .or_else(|| is_passed_verdict(&ev.outcome));
                        if let Some(p) = passed {
                            task.first_verification_passed = Some(p);
                        }
                    }
                } else if ev.action.contains("task.complete") {
                    // Ledger-only task completion fallback when workbench has no row.
                    let ts_ms = parse_timestamp_ms(&ev.ts_utc);
                    let actor_k = if ev.actor_kind == "agent" {
                        "agent".to_string()
                    } else {
                        "human".to_string()
                    };
                    let agent_k = if ev.actor_kind == "agent" {
                        ev.actor_id.as_deref().map(normalize_agent_label)
                    } else {
                        None
                    };
                    let passed = ev
                        .verdict_json
                        .as_deref()
                        .and_then(|vj| serde_json::from_str::<serde_json::Value>(vj).ok())
                        .and_then(|v| v.get("passed").and_then(|b| b.as_bool()))
                        .or_else(|| is_passed_verdict(&ev.outcome));
                    let idx = task_facts.len();
                    task_facts.push(TaskFact {
                        id: task_id.clone(),
                        status: "done".to_string(),
                        created_ms: ts_ms
                            .zip(ev.duration_ms)
                            .map(|(end, dur)| end.saturating_sub(dur.max(0))),
                        started_ms: ts_ms
                            .zip(ev.duration_ms)
                            .map(|(end, dur)| end.saturating_sub(dur.max(0))),
                        completed_ms: ts_ms,
                        reopened: false,
                        run_count: u64::from(ev.actor_kind == "agent"),
                        actor_kind: actor_k,
                        agent_kind: agent_k,
                        first_verification_passed: passed,
                    });
                    task_map.insert(task_id.clone(), idx);
                }
            }
            if page.events.len() < LEDGER_PAGE_SIZE as usize || min_id == i64::MAX {
                break;
            }
            cursor = Some(min_id);
        }
    }

    if !canonical_repos.is_empty() && !ledger_available {
        caveats.push(
            "No local ledger (ledger.sqlite) found for the selected repository; PR history and spend attribution are unmeasured."
                .to_string(),
        );
    }

    // 3. Filter tasks by actor_filter and compute task metrics & outcomes.
    let filtered_tasks: Vec<&TaskFact> = task_facts
        .iter()
        .filter(|t| actor == "all" || t.actor_kind == actor)
        .collect();

    let week_keys = build_week_keys(start_ms, end_ms);
    let mut weekly_created: BTreeMap<String, u64> =
        week_keys.iter().map(|k| (k.clone(), 0)).collect();
    let mut weekly_completed: BTreeMap<String, u64> =
        week_keys.iter().map(|k| (k.clone(), 0)).collect();
    let mut pre_window_created: u64 = 0;
    let mut pre_window_completed: u64 = 0;

    let mut completed_count: u64 = 0;
    let mut open_count: u64 = 0;
    let mut cycle_hours_all: Vec<f64> = Vec::new();
    let mut cycle_buckets = DurationBuckets::default();

    let mut verified_tasks: u64 = 0;
    let mut first_pass_verified_tasks: u64 = 0;
    let mut rework_evaluated_tasks: u64 = 0;
    let mut reopened_tasks: u64 = 0;
    let mut repeated_run_tasks: u64 = 0;
    let mut rework_tasks: u64 = 0;

    #[derive(Default)]
    struct ActorAccum {
        completed_tasks: u64,
        cycle_hours: Vec<f64>,
        verified_tasks: u64,
        first_pass_verified_tasks: u64,
        rework_evaluated_tasks: u64,
        rework_tasks: u64,
    }
    let mut actor_accums: BTreeMap<String, ActorAccum> = BTreeMap::new();
    let mut agent_task_accums: BTreeMap<String, ActorAccum> = BTreeMap::new();

    for t in &filtered_tasks {
        if let Some(c_ms) = t.created_ms {
            if c_ms < start_ms {
                pre_window_created = pre_window_created.saturating_add(1);
            } else if c_ms <= end_ms {
                let wk = week_start_label(c_ms);
                *weekly_created.entry(wk).or_insert(0) += 1;
            }
        }

        if is_done_status(&t.status) {
            if let Some(done_ms) = t.completed_ms {
                if done_ms < start_ms {
                    pre_window_completed = pre_window_completed.saturating_add(1);
                    continue;
                }
                if done_ms > end_ms {
                    continue;
                }
                completed_count = completed_count.saturating_add(1);
                let wk = week_start_label(done_ms);
                *weekly_completed.entry(wk).or_insert(0) += 1;

                let origin_ms = t.started_ms.or(t.created_ms);
                let cycle_h = origin_ms.map(|s| ((done_ms - s).max(0) as f64) / MS_PER_HOUR);
                if let Some(h) = cycle_h {
                    cycle_hours_all.push(h);
                    cycle_buckets.record_hours(h);
                }

                let act = actor_accums.entry(t.actor_kind.clone()).or_default();
                act.completed_tasks = act.completed_tasks.saturating_add(1);
                if let Some(h) = cycle_h {
                    act.cycle_hours.push(h);
                }

                rework_evaluated_tasks = rework_evaluated_tasks.saturating_add(1);
                act.rework_evaluated_tasks = act.rework_evaluated_tasks.saturating_add(1);
                let has_repeated_runs = t.run_count > 1;
                let has_rework = t.reopened || has_repeated_runs;
                if t.reopened {
                    reopened_tasks = reopened_tasks.saturating_add(1);
                }
                if has_repeated_runs {
                    repeated_run_tasks = repeated_run_tasks.saturating_add(1);
                }
                if has_rework {
                    rework_tasks = rework_tasks.saturating_add(1);
                    act.rework_tasks = act.rework_tasks.saturating_add(1);
                }

                if let Some(passed) = t.first_verification_passed {
                    verified_tasks = verified_tasks.saturating_add(1);
                    act.verified_tasks = act.verified_tasks.saturating_add(1);
                    if passed {
                        first_pass_verified_tasks = first_pass_verified_tasks.saturating_add(1);
                        act.first_pass_verified_tasks =
                            act.first_pass_verified_tasks.saturating_add(1);
                    }
                }

                if t.actor_kind == "agent" {
                    let ak = t.agent_kind.clone().unwrap_or_else(|| "agent".to_string());
                    let ag = agent_task_accums.entry(ak).or_default();
                    ag.completed_tasks = ag.completed_tasks.saturating_add(1);
                    ag.rework_evaluated_tasks = ag.rework_evaluated_tasks.saturating_add(1);
                    if has_rework {
                        ag.rework_tasks = ag.rework_tasks.saturating_add(1);
                    }
                    if let Some(passed) = t.first_verification_passed {
                        ag.verified_tasks = ag.verified_tasks.saturating_add(1);
                        if passed {
                            ag.first_pass_verified_tasks =
                                ag.first_pass_verified_tasks.saturating_add(1);
                        }
                    }
                }
            }
        } else {
            open_count = open_count.saturating_add(1);
            // Count verification / rework on in-flight tasks that already ran verification in window.
            if let Some(passed) = t.first_verification_passed {
                let in_window = t
                    .started_ms
                    .or(t.created_ms)
                    .is_none_or(|ms| ms >= start_ms && ms <= end_ms);
                if in_window {
                    verified_tasks = verified_tasks.saturating_add(1);
                    let act = actor_accums.entry(t.actor_kind.clone()).or_default();
                    act.verified_tasks = act.verified_tasks.saturating_add(1);
                    if passed {
                        first_pass_verified_tasks = first_pass_verified_tasks.saturating_add(1);
                        act.first_pass_verified_tasks =
                            act.first_pass_verified_tasks.saturating_add(1);
                    }
                }
            }
        }
    }

    cycle_hours_all.sort_by(|a, b| a.total_cmp(b));
    let mut cum_created = pre_window_created;
    let mut cum_completed = pre_window_completed;
    let mut weekly_throughput = Vec::with_capacity(week_keys.len());
    for wk in &week_keys {
        let cr = *weekly_created.get(wk).unwrap_or(&0);
        let co = *weekly_completed.get(wk).unwrap_or(&0);
        cum_created = cum_created.saturating_add(cr);
        cum_completed = cum_completed.saturating_add(co);
        weekly_throughput.push(WeeklyTaskBucket {
            week_start: wk.clone(),
            created: cr,
            completed: co,
            cumulative_created: cum_created,
            cumulative_completed: cum_completed,
            open_backlog: cum_created.saturating_sub(cum_completed),
        });
    }

    let mut by_actor = Vec::new();
    for kind in ["agent", "human"] {
        if actor != "all" && actor != kind {
            continue;
        }
        let mut acc = actor_accums.remove(kind).unwrap_or_default();
        acc.cycle_hours.sort_by(|a, b| a.total_cmp(b));
        by_actor.push(ActorOutcomeBreakdown {
            actor_kind: kind.to_string(),
            completed_tasks: acc.completed_tasks,
            median_cycle_time_hours: percentile(&acc.cycle_hours, 0.50),
            verified_tasks: acc.verified_tasks,
            first_pass_verified_tasks: acc.first_pass_verified_tasks,
            first_pass_verification_rate_pct: pct(
                acc.first_pass_verified_tasks,
                acc.verified_tasks,
            ),
            rework_evaluated_tasks: acc.rework_evaluated_tasks,
            rework_tasks: acc.rework_tasks,
            rework_rate_pct: pct(acc.rework_tasks, acc.rework_evaluated_tasks),
        });
    }

    // 4. Compute historical PR review & merge turnaround from delivery_pr_history.
    let pr_history_available = !pr_records.is_empty();
    if !pr_history_available {
        caveats.push(
            "No historical pull request timestamps are stored locally yet. Fetch PRs or run Sync PR history while online to populate review and merge latency."
                .to_string(),
        );
    }

    let mut pr_merged_count: u64 = 0;
    let mut pr_closed_unmerged_count: u64 = 0;
    let mut pr_open_count: u64 = 0;
    let mut pr_review_hours: Vec<f64> = Vec::new();
    let mut pr_merge_hours: Vec<f64> = Vec::new();
    let mut pr_review_buckets = DurationBuckets::default();
    let mut pr_merge_buckets = DurationBuckets::default();
    let mut weekly_pr_merged: BTreeMap<String, u64> =
        week_keys.iter().map(|k| (k.clone(), 0)).collect();
    let mut weekly_pr_closed: BTreeMap<String, u64> =
        week_keys.iter().map(|k| (k.clone(), 0)).collect();

    for pr in &pr_records {
        if actor != "all" && pr.actor_kind != "unknown" && pr.actor_kind != actor {
            continue;
        }
        let created_ms = parse_timestamp_ms(&pr.created_at);
        let review_ms = parse_timestamp_ms(&pr.first_review_at);
        let merged_ms = parse_timestamp_ms(&pr.merged_at);
        let closed_ms = parse_timestamp_ms(&pr.closed_at);
        let state_upper = pr.state.trim().to_ascii_uppercase();

        let anchor_ms = merged_ms.or(closed_ms).or(created_ms);
        let in_window = anchor_ms.is_some_and(|ms| ms >= start_ms && ms <= end_ms);
        if !in_window {
            continue;
        }

        if state_upper == "MERGED" || merged_ms.is_some() {
            pr_merged_count = pr_merged_count.saturating_add(1);
            if let Some(m_ms) = merged_ms {
                let wk = week_start_label(m_ms);
                *weekly_pr_merged.entry(wk).or_insert(0) += 1;
                if let Some(c_ms) = created_ms {
                    let h = ((m_ms - c_ms).max(0) as f64) / MS_PER_HOUR;
                    pr_merge_hours.push(h);
                    pr_merge_buckets.record_hours(h);
                }
            }
        } else if state_upper == "CLOSED" || closed_ms.is_some() {
            pr_closed_unmerged_count = pr_closed_unmerged_count.saturating_add(1);
            if let Some(cl_ms) = closed_ms {
                let wk = week_start_label(cl_ms);
                *weekly_pr_closed.entry(wk).or_insert(0) += 1;
            }
        } else {
            pr_open_count = pr_open_count.saturating_add(1);
        }

        if !pr.is_draft {
            if let (Some(c_ms), Some(r_ms)) = (created_ms, review_ms) {
                let h = ((r_ms - c_ms).max(0) as f64) / MS_PER_HOUR;
                pr_review_hours.push(h);
                pr_review_buckets.record_hours(h);
            }
        }
    }

    pr_review_hours.sort_by(|a, b| a.total_cmp(b));
    pr_merge_hours.sort_by(|a, b| a.total_cmp(b));
    let weekly_merged: Vec<WeeklyPrBucket> = week_keys
        .iter()
        .map(|wk| WeeklyPrBucket {
            week_start: wk.clone(),
            merged: *weekly_pr_merged.get(wk).unwrap_or(&0),
            closed_unmerged: *weekly_pr_closed.get(wk).unwrap_or(&0),
        })
        .collect();

    // 5. Aggregate local AI spend and correlate cost per completed task & per merged PR.
    let mut total_cost_nano: u64 = 0;
    let mut total_input_tokens: u64 = 0;
    let mut total_output_tokens: u64 = 0;
    let mut spend_available = false;

    #[derive(Default)]
    struct SpendAccum {
        cost_nano: u64,
        input_tokens: u64,
        output_tokens: u64,
    }
    let mut spend_by_agent: BTreeMap<String, SpendAccum> = BTreeMap::new();

    if actor != "human" {
        let mut periods = BTreeSet::new();
        let mut day_cursor = start_ms.div_euclid(MS_PER_DAY_I64);
        let end_day = end_ms.div_euclid(MS_PER_DAY_I64);
        while day_cursor <= end_day {
            periods.insert(format_ym_from_days(day_cursor));
            day_cursor += 15;
        }
        periods.insert(format_ym_from_days(end_day));

        for repo in &canonical_repos {
            for ym in &periods {
                if let Ok(summary) = spend_summary_in_dir(repo, config_dir, None, Some(ym)) {
                    if !summary.sessions.is_empty() || summary.month_cost_nano_usd > 0 {
                        spend_available = true;
                    }
                    total_cost_nano = total_cost_nano.saturating_add(summary.month_cost_nano_usd);
                    total_input_tokens =
                        total_input_tokens.saturating_add(summary.total_input_tokens);
                    total_output_tokens =
                        total_output_tokens.saturating_add(summary.total_output_tokens);
                    for s in &summary.sessions {
                        let ak = normalize_agent_label(&s.agent_kind);
                        let entry = spend_by_agent.entry(ak).or_default();
                        entry.cost_nano = entry.cost_nano.saturating_add(s.cost_nano_usd);
                        entry.input_tokens = entry.input_tokens.saturating_add(s.input_tokens);
                        entry.output_tokens = entry.output_tokens.saturating_add(s.output_tokens);
                    }
                }
            }
        }
    }

    let total_cost_usd = round2((total_cost_nano as f64) / NANO_PER_USD);
    let total_tokens = total_input_tokens.saturating_add(total_output_tokens);
    let cost_per_completed_task_usd = if completed_count > 0 && spend_available {
        Some(round2(
            ((total_cost_nano as f64) / NANO_PER_USD) / (completed_count as f64),
        ))
    } else {
        None
    };
    let tokens_per_completed_task = if completed_count > 0 && spend_available {
        Some(total_tokens / completed_count)
    } else {
        None
    };
    let cost_per_merged_pr_usd = if pr_merged_count > 0 && spend_available {
        Some(round2(
            ((total_cost_nano as f64) / NANO_PER_USD) / (pr_merged_count as f64),
        ))
    } else {
        None
    };
    let tokens_per_merged_pr = if pr_merged_count > 0 && spend_available {
        Some(total_tokens / pr_merged_count)
    } else {
        None
    };

    let all_agent_keys: BTreeSet<String> = agent_task_accums
        .keys()
        .chain(spend_by_agent.keys())
        .cloned()
        .collect();
    let mut by_agent = Vec::with_capacity(all_agent_keys.len());
    for ak in all_agent_keys {
        let t_acc = agent_task_accums.get(&ak);
        let s_acc = spend_by_agent.get(&ak);
        let c_tasks = t_acc.map_or(0, |a| a.completed_tasks);
        let v_tasks = t_acc.map_or(0, |a| a.verified_tasks);
        let fp_tasks = t_acc.map_or(0, |a| a.first_pass_verified_tasks);
        let rw_eval = t_acc.map_or(0, |a| a.rework_evaluated_tasks);
        let rw_tasks = t_acc.map_or(0, |a| a.rework_tasks);
        let nano = s_acc.map_or(0, |s| s.cost_nano);
        let in_tok = s_acc.map_or(0, |s| s.input_tokens);
        let out_tok = s_acc.map_or(0, |s| s.output_tokens);
        let usd = round2((nano as f64) / NANO_PER_USD);
        let cost_per_task = if c_tasks > 0 && nano > 0 {
            Some(round2(((nano as f64) / NANO_PER_USD) / (c_tasks as f64)))
        } else {
            None
        };
        by_agent.push(AgentEfficiencyRow {
            agent_kind: ak,
            completed_tasks: c_tasks,
            verified_tasks: v_tasks,
            first_pass_rate_pct: pct(fp_tasks, v_tasks),
            rework_rate_pct: pct(rw_tasks, rw_eval),
            total_cost_usd: usd,
            total_cost_nano_usd: nano,
            total_input_tokens: in_tok,
            total_output_tokens: out_tok,
            total_tokens: in_tok.saturating_add(out_tok),
            cost_per_completed_task_usd: cost_per_task,
        });
    }

    Ok(LocalDeliveryReport {
        window_days: window,
        window_start_utc,
        window_end_utc: window_end_utc.clone(),
        actor_filter: actor,
        repo_paths: canonical_repos,
        measured_at_utc: window_end_utc,
        tasks: TaskDeliveryMetrics {
            completed_count,
            open_count,
            cycle_time_sample_count: cycle_hours_all.len() as u64,
            median_cycle_time_hours: percentile(&cycle_hours_all, 0.50),
            p90_cycle_time_hours: percentile(&cycle_hours_all, 0.90),
            cycle_time_buckets: cycle_buckets,
            weekly_throughput,
        },
        pull_requests: PrDeliveryMetrics {
            merged_count: pr_merged_count,
            closed_unmerged_count: pr_closed_unmerged_count,
            open_count: pr_open_count,
            review_sample_count: pr_review_hours.len() as u64,
            merge_sample_count: pr_merge_hours.len() as u64,
            median_time_to_first_review_hours: percentile(&pr_review_hours, 0.50),
            p90_time_to_first_review_hours: percentile(&pr_review_hours, 0.90),
            median_time_to_merge_hours: percentile(&pr_merge_hours, 0.50),
            p90_time_to_merge_hours: percentile(&pr_merge_hours, 0.90),
            review_buckets: pr_review_buckets,
            merge_buckets: pr_merge_buckets,
            weekly_merged,
        },
        outcomes: OutcomeMetrics {
            verified_tasks,
            first_pass_verified_tasks,
            first_pass_verification_rate_pct: pct(first_pass_verified_tasks, verified_tasks),
            rework_evaluated_tasks,
            reopened_tasks,
            repeated_run_tasks,
            rework_tasks,
            rework_rate_pct: pct(rework_tasks, rework_evaluated_tasks),
            by_actor,
        },
        efficiency: CostEfficiencyMetrics {
            total_cost_usd,
            total_cost_nano_usd: total_cost_nano,
            total_input_tokens,
            total_output_tokens,
            total_tokens,
            cost_per_completed_task_usd,
            tokens_per_completed_task,
            cost_per_merged_pr_usd,
            tokens_per_merged_pr,
            by_agent,
        },
        completeness: DeliveryCompleteness {
            workbench_available,
            ledger_available,
            pr_history_available,
            spend_available,
            truncated,
            caveats,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::{append, record_pr_history, ActorKind, Draft, Outcome, PrHistoryRecord};
    use tempfile::TempDir;

    fn init_git_repo(dir: &Path) {
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir)
            .status()
            .expect("git init");
        assert!(status.success());
    }

    fn seed_workbench_db(path: &Path, repo_path: &str, now_ms: i64) {
        let conn = Connection::open(path).expect("open workbench.sqlite");
        conn.execute_batch(
            r#"
            CREATE TABLE work_repositories (
                id TEXT PRIMARY KEY,
                revision INTEGER NOT NULL,
                body TEXT NOT NULL,
                identity_key TEXT
            );
            CREATE TABLE work_items (
                id TEXT PRIMARY KEY,
                revision INTEGER NOT NULL,
                body TEXT NOT NULL,
                deleted INTEGER NOT NULL DEFAULT 0,
                primary_repository_id TEXT,
                status TEXT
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
                revision INTEGER NOT NULL,
                body TEXT NOT NULL,
                task_id TEXT,
                state TEXT,
                created_at INTEGER,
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
        .expect("create schema");

        let repo_body = serde_json::json!({ "path": repo_path }).to_string();
        conn.execute(
            "INSERT INTO work_repositories (id, revision, body, identity_key) VALUES ('repo_1', 1, ?1, ?2)",
            rusqlite::params![repo_body, repo_path],
        )
        .expect("insert repo");

        let t1_start = now_ms - 30 * MS_PER_HOUR_I64;
        let t1_done = now_ms - 26 * MS_PER_HOUR_I64; // 4h cycle time
        let t2_start = now_ms - 20 * MS_PER_HOUR_I64;
        let t2_done = now_ms - 10 * MS_PER_HOUR_I64; // 10h cycle time
        let t3_created = now_ms - 5 * MS_PER_HOUR_I64;

        // Task 1: agent task, 1 run, passed first verification -> no rework
        conn.execute(
            "INSERT INTO work_items (id, revision, body, deleted, primary_repository_id, status) VALUES ('task_1', 2, ?1, 0, 'repo_1', 'done')",
            [serde_json::json!({"status": "done", "created_at": t1_start}).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO work_events (kind, entity_id, revision, at, payload) VALUES ('task.updated', 'task_1', 1, ?1, ?2)",
            rusqlite::params![t1_start, serde_json::json!({"status": "in_progress"}).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO work_events (kind, entity_id, revision, at, payload) VALUES ('task.updated', 'task_1', 2, ?1, ?2)",
            rusqlite::params![t1_done, serde_json::json!({"status": "done"}).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO work_runs (id, revision, body, task_id, state, created_at, session_id) VALUES ('run_1', 1, ?1, 'task_1', 'exited', ?2, 'sess_1')",
            rusqlite::params![serde_json::json!({"agent_kind": "claude"}).to_string(), t1_start],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO verification_runs (id, task_id, status, started_at) VALUES ('ver_1', 'task_1', 'passed', ?1)",
            [format_rfc3339_utc(now_ms - 27 * MS_PER_HOUR_I64)],
        )
        .unwrap();

        // Task 2: agent task, 2 runs (repeated run) + reopened, failed first verification then passed
        conn.execute(
            "INSERT INTO work_items (id, revision, body, deleted, primary_repository_id, status) VALUES ('task_2', 4, ?1, 0, 'repo_1', 'done')",
            [serde_json::json!({"status": "done", "created_at": t2_start}).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO work_events (kind, entity_id, revision, at, payload) VALUES ('task.updated', 'task_2', 1, ?1, ?2)",
            rusqlite::params![t2_start, serde_json::json!({"status": "in_progress"}).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO work_events (kind, entity_id, revision, at, payload) VALUES ('task.updated', 'task_2', 2, ?1, ?2)",
            rusqlite::params![t2_start + 3_600_000, serde_json::json!({"status": "review"}).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO work_events (kind, entity_id, revision, at, payload) VALUES ('task.updated', 'task_2', 3, ?1, ?2)",
            rusqlite::params![t2_start + 7_200_000, serde_json::json!({"status": "in_progress"}).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO work_events (kind, entity_id, revision, at, payload) VALUES ('task.updated', 'task_2', 4, ?1, ?2)",
            rusqlite::params![t2_done, serde_json::json!({"status": "done"}).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO work_runs (id, revision, body, task_id, state, created_at, session_id) VALUES ('run_2a', 1, ?1, 'task_2', 'exited', ?2, 'sess_2a')",
            rusqlite::params![serde_json::json!({"agent_kind": "claude"}).to_string(), t2_start],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO work_runs (id, revision, body, task_id, state, created_at, session_id) VALUES ('run_2b', 1, ?1, 'task_2', 'exited', ?2, 'sess_2b')",
            rusqlite::params![serde_json::json!({"agent_kind": "claude"}).to_string(), t2_start + 7_200_000],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO verification_runs (id, task_id, status, started_at) VALUES ('ver_2a', 'task_2', 'failed', ?1)",
            [format_rfc3339_utc(now_ms - 15 * MS_PER_HOUR_I64)],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO verification_runs (id, task_id, status, started_at) VALUES ('ver_2b', 'task_2', 'passed', ?1)",
            [format_rfc3339_utc(now_ms - 11 * MS_PER_HOUR_I64)],
        )
        .unwrap();

        // Task 3: open human task
        conn.execute(
            "INSERT INTO work_items (id, revision, body, deleted, primary_repository_id, status) VALUES ('task_3', 1, ?1, 0, 'repo_1', 'in_progress')",
            [serde_json::json!({"status": "in_progress", "created_at": t3_created}).to_string()],
        )
        .unwrap();
    }

    #[test]
    fn computes_offline_delivery_metrics_from_workbench_ledger_and_pr_history() {
        let tmp = TempDir::new().unwrap();
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        init_git_repo(&repo_dir);
        crate::test_support::trust_repo(&repo_dir);
        let repo_str = repo_dir.to_string_lossy().into_owned();
        let wb_path = tmp.path().join("workbench.sqlite");
        let cfg_dir = tmp.path().join("cfg");
        std::fs::create_dir_all(&cfg_dir).unwrap();

        let now_ms = now_utc_ms();
        seed_workbench_db(&wb_path, &repo_str, now_ms);

        // Persist historical PR timestamps locally
        let pr_records = vec![
            PrHistoryRecord {
                pr_number: 10,
                state: "MERGED".into(),
                is_draft: false,
                created_at: format_rfc3339_utc(now_ms - 24 * MS_PER_HOUR_I64),
                first_review_at: format_rfc3339_utc(now_ms - 22 * MS_PER_HOUR_I64), // 2h review
                closed_at: format_rfc3339_utc(now_ms - 18 * MS_PER_HOUR_I64),
                merged_at: format_rfc3339_utc(now_ms - 18 * MS_PER_HOUR_I64), // 6h merge
                updated_at: format_rfc3339_utc(now_ms - 18 * MS_PER_HOUR_I64),
                actor_kind: "agent".into(),
                fetched_at: format_rfc3339_utc(now_ms),
            },
            PrHistoryRecord {
                pr_number: 11,
                state: "MERGED".into(),
                is_draft: false,
                created_at: format_rfc3339_utc(now_ms - 16 * MS_PER_HOUR_I64),
                first_review_at: format_rfc3339_utc(now_ms - 12 * MS_PER_HOUR_I64), // 4h review
                closed_at: format_rfc3339_utc(now_ms - 6 * MS_PER_HOUR_I64),
                merged_at: format_rfc3339_utc(now_ms - 6 * MS_PER_HOUR_I64), // 10h merge
                updated_at: format_rfc3339_utc(now_ms - 6 * MS_PER_HOUR_I64),
                actor_kind: "human".into(),
                fetched_at: format_rfc3339_utc(now_ms),
            },
        ];
        record_pr_history(&repo_str, &pr_records).expect("record_pr_history");

        // Record local session.usage spend event in ledger
        let _ = append(Draft {
            repo_path: repo_str.clone(),
            worktree_path: None,
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("sess_1".into()),
            task_id: Some("task_1".into()),
            action: "session.usage".into(),
            object: None,
            argv_json: None,
            outcome: Some(Outcome::Ok),
            verdict_json: None,
            before_ref: None,
            after_ref: None,
            duration_ms: None,
            detail_json: Some(
                serde_json::json!({
                    "model": "claude-sonnet-4-6",
                    "usage": {
                        "input": 100_000,
                        "output": 20_000,
                        "cache_read": 0,
                        "cache_creation": 0
                    }
                })
                .to_string(),
            ),
            event_stamp: None,
        });

        let report = local_delivery_report_with_paths(
            &[repo_str.clone()],
            Some(30),
            Some("all"),
            Some(&wb_path),
            Some(&cfg_dir),
            Some(now_ms),
        )
        .expect("local_delivery_report");

        assert!(report.completeness.workbench_available);
        assert!(report.completeness.ledger_available);
        assert!(report.completeness.pr_history_available);
        assert!(report.completeness.spend_available);

        // Task cycle time: 4h and 10h -> median 7.0h
        assert_eq!(report.tasks.completed_count, 2);
        assert_eq!(report.tasks.open_count, 1);
        assert_eq!(report.tasks.median_cycle_time_hours, Some(7.0));

        // Outcomes: 1 of 2 passed first verification (50%), 1 of 2 had rework (50%)
        assert_eq!(report.outcomes.verified_tasks, 2);
        assert_eq!(report.outcomes.first_pass_verified_tasks, 1);
        assert_eq!(report.outcomes.first_pass_verification_rate_pct, Some(50.0));
        assert_eq!(report.outcomes.reopened_tasks, 1);
        assert_eq!(report.outcomes.repeated_run_tasks, 1);
        assert_eq!(report.outcomes.rework_tasks, 1);
        assert_eq!(report.outcomes.rework_rate_pct, Some(50.0));

        // PR turnaround: review 2h & 4h -> median 3.0h; merge 6h & 10h -> median 8.0h
        assert_eq!(report.pull_requests.merged_count, 2);
        assert_eq!(
            report.pull_requests.median_time_to_first_review_hours,
            Some(3.0)
        );
        assert_eq!(report.pull_requests.median_time_to_merge_hours, Some(8.0));

        // Cost efficiency: spend > 0, divided across 2 completed tasks and 2 merged PRs
        assert!(report.efficiency.total_cost_usd > 0.0);
        assert!(report.efficiency.cost_per_completed_task_usd.is_some());
        assert!(report.efficiency.cost_per_merged_pr_usd.is_some());

        // Filtering by actor_filter="human" excludes agent tasks
        let human_report = local_delivery_report_with_paths(
            &[repo_str],
            Some(30),
            Some("human"),
            Some(&wb_path),
            Some(&cfg_dir),
            Some(now_ms),
        )
        .expect("human report");
        assert_eq!(human_report.tasks.completed_count, 0);
        assert_eq!(human_report.tasks.open_count, 1);
        assert_eq!(human_report.efficiency.cost_per_completed_task_usd, None);
    }

    #[test]
    fn reports_honest_caveats_when_stores_are_missing() {
        let tmp = TempDir::new().unwrap();
        let missing_wb = tmp.path().join("does-not-exist.sqlite");
        let report = local_delivery_report_with_paths(
            &[],
            Some(30),
            Some("all"),
            Some(&missing_wb),
            None,
            None,
        )
        .expect("report without stores");
        assert!(!report.completeness.workbench_available);
        assert!(!report.completeness.pr_history_available);
        assert!(!report.completeness.caveats.is_empty());
        assert_eq!(report.tasks.median_cycle_time_hours, None);
        assert_eq!(report.outcomes.first_pass_verification_rate_pct, None);
        assert_eq!(report.efficiency.cost_per_completed_task_usd, None);
    }
}
