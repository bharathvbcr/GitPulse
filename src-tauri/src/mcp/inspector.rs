//! Live MCP Call Inspector bounded ring buffer.
//!
//! Records recent `waylode-mcp` tool invocations in a fixed-capacity (512-entry)
//! ring buffer with timestamp, tool name, repo path, latency_ms, payload_bytes,
//! ok/error status, and `deadline_expired` / `walk_incomplete` / `truncated` flags.

#[cfg(feature = "gui")]
use crate::commands::off_thread;
#[cfg(feature = "gui")]
use crate::ipc_error::IpcError;
use crate::ledger::ids;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Bounded capacity of the live MCP Call Inspector ring buffer.
pub const DEFAULT_INSPECTOR_CAPACITY: usize = 512;
/// Default number of recent records returned when `limit` is omitted.
pub const DEFAULT_INSPECTOR_LIMIT: usize = 100;

/// One recorded `waylode-mcp` tool invocation (`#138` wire shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCallRecord {
    pub seq: u64,
    pub timestamp: String,
    pub tool_name: String,
    pub repo_path: Option<String>,
    pub latency_ms: u64,
    pub payload_bytes: usize,
    pub ok: bool,
    pub error: Option<String>,
    pub deadline_expired: bool,
    pub walk_incomplete: bool,
    pub truncated: bool,
}

/// Snapshot returned to the Live MCP Call Inspector UI (`#138` wire shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpInspectorSnapshot {
    pub total_recorded: usize,
    pub error_count: usize,
    pub truncated_count: usize,
    pub entries: Vec<McpCallRecord>,
}

/// Per-tool breakdown inside [`McpInspectorStats`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolInspectorStats {
    pub calls: usize,
    pub errors: usize,
    pub avg_latency_ms: u64,
    pub max_latency_ms: u64,
    pub total_payload_bytes: usize,
}

/// Aggregate summary statistics across retained ring-buffer entries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpInspectorStats {
    pub total_recorded: usize,
    pub retained: usize,
    pub error_count: usize,
    pub deadline_expired_count: usize,
    pub walk_incomplete_count: usize,
    pub truncated_count: usize,
    pub avg_latency_ms: u64,
    pub p95_latency_ms: u64,
    pub total_payload_bytes: usize,
    pub by_tool: BTreeMap<String, ToolInspectorStats>,
}

/// Diagnostic flags extracted from a tool payload before budget fitting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct McpPayloadFlags {
    pub payload_ok: bool,
    pub deadline_expired: bool,
    pub walk_incomplete: bool,
    pub truncated: bool,
}

#[derive(Debug)]
struct RingState {
    capacity: usize,
    total_recorded: usize,
    entries: VecDeque<McpCallRecord>,
}

/// Thread-safe bounded ring buffer for MCP tool call telemetry.
pub struct McpCallInspector {
    seq: AtomicU64,
    state: Mutex<RingState>,
}

impl McpCallInspector {
    /// Creates a ring buffer retaining at most `capacity` (minimum 1) entries.
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            seq: AtomicU64::new(1),
            state: Mutex::new(RingState {
                capacity: cap,
                total_recorded: 0,
                entries: VecDeque::with_capacity(cap),
            }),
        }
    }

    /// Process-wide singleton ring buffer (512-entry capacity).
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<McpCallInspector> = OnceLock::new();
        GLOBAL.get_or_init(|| Self::with_capacity(DEFAULT_INSPECTOR_CAPACITY))
    }

    /// Appends a call record, evicting the oldest record once full.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &self,
        tool_name: &str,
        repo_path: Option<String>,
        latency: Duration,
        payload_bytes: usize,
        ok: bool,
        error: Option<&str>,
        deadline_expired: bool,
        walk_incomplete: bool,
        truncated: bool,
    ) -> McpCallRecord {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let timestamp = ids::iso8601_utc(ids::now_millis());
        let sanitized_error = error.map(dc_redact::redact_secrets);
        let sanitized_repo = repo_path.map(|r| dc_redact::redact_secrets(&r));
        let record = McpCallRecord {
            seq,
            timestamp,
            tool_name: tool_name.to_string(),
            repo_path: sanitized_repo,
            latency_ms: latency.as_millis() as u64,
            payload_bytes,
            ok,
            error: sanitized_error,
            deadline_expired,
            walk_incomplete,
            truncated,
        };

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.entries.len() >= guard.capacity {
            guard.entries.pop_front();
        }
        guard.total_recorded += 1;
        guard.entries.push_back(record.clone());
        record
    }

    /// Queries recent calls newest-first, optionally filtered by `tool_filter`
    /// (case-insensitive substring match) and capped at `limit`.
    pub fn snapshot(
        &self,
        tool_filter: Option<&str>,
        limit: Option<usize>,
    ) -> McpInspectorSnapshot {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let filter_lower = tool_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let lim = limit
            .unwrap_or(DEFAULT_INSPECTOR_LIMIT)
            .clamp(1, DEFAULT_INSPECTOR_CAPACITY);

        let mut error_count = 0usize;
        let mut truncated_count = 0usize;
        let mut entries = Vec::new();

        for rec in guard.entries.iter().rev() {
            if let Some(ref f) = filter_lower {
                if !rec.tool_name.to_ascii_lowercase().contains(f) {
                    continue;
                }
            }
            if !rec.ok {
                error_count += 1;
            }
            if rec.truncated {
                truncated_count += 1;
            }
            if entries.len() < lim {
                entries.push(rec.clone());
            }
        }

        McpInspectorSnapshot {
            total_recorded: guard.total_recorded,
            error_count,
            truncated_count,
            entries,
        }
    }

    /// Computes summary latency & flag statistics across retained entries.
    pub fn stats(&self) -> McpInspectorStats {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let retained = guard.entries.len();
        let mut error_count = 0usize;
        let mut deadline_expired_count = 0usize;
        let mut walk_incomplete_count = 0usize;
        let mut truncated_count = 0usize;
        let mut total_latency: u64 = 0;
        let mut total_payload_bytes = 0usize;
        let mut latencies: Vec<u64> = Vec::with_capacity(retained);
        let mut by_tool: BTreeMap<String, ToolInspectorStats> = BTreeMap::new();

        for rec in &guard.entries {
            if !rec.ok {
                error_count += 1;
            }
            if rec.deadline_expired {
                deadline_expired_count += 1;
            }
            if rec.walk_incomplete {
                walk_incomplete_count += 1;
            }
            if rec.truncated {
                truncated_count += 1;
            }
            total_latency = total_latency.saturating_add(rec.latency_ms);
            total_payload_bytes = total_payload_bytes.saturating_add(rec.payload_bytes);
            latencies.push(rec.latency_ms);

            let t = by_tool.entry(rec.tool_name.clone()).or_default();
            t.calls += 1;
            if !rec.ok {
                t.errors += 1;
            }
            t.avg_latency_ms = t.avg_latency_ms.saturating_add(rec.latency_ms);
            t.max_latency_ms = t.max_latency_ms.max(rec.latency_ms);
            t.total_payload_bytes = t.total_payload_bytes.saturating_add(rec.payload_bytes);
        }

        for t in by_tool.values_mut() {
            if t.calls > 0 {
                t.avg_latency_ms /= t.calls as u64;
            }
        }
        latencies.sort_unstable();
        let p95_latency_ms = if latencies.is_empty() {
            0
        } else {
            let idx = ((latencies.len() * 95).saturating_sub(1)) / 100;
            latencies[idx]
        };
        let avg_latency_ms = if retained > 0 {
            total_latency / (retained as u64)
        } else {
            0
        };

        McpInspectorStats {
            total_recorded: guard.total_recorded,
            retained,
            error_count,
            deadline_expired_count,
            walk_incomplete_count,
            truncated_count,
            avg_latency_ms,
            p95_latency_ms,
            total_payload_bytes,
            by_tool,
        }
    }
}

/// Inspects a tool payload before `budget::fit` moves it, extracting
/// `deadline_expired`, `walk_incomplete`, `truncated`, and `ok`.
pub fn extract_payload_flags(payload: &Value) -> McpPayloadFlags {
    let payload_ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(true);
    let deadline_expired = has_truthy_flag(payload, "deadline_expired");
    let walk_incomplete = has_walk_incomplete(payload);
    let truncated = has_truthy_flag(payload, "truncated")
        || payload.get("result_truncation").is_some()
        || payload.get("bulletin_truncated").and_then(Value::as_bool) == Some(true)
        || payload.get("claims_truncated").and_then(Value::as_bool) == Some(true);
    McpPayloadFlags {
        payload_ok,
        deadline_expired,
        walk_incomplete,
        truncated,
    }
}

fn has_truthy_flag(value: &Value, key: &str) -> bool {
    match value {
        Value::Object(map) => {
            if map.get(key).and_then(Value::as_bool) == Some(true) {
                return true;
            }
            map.values().any(|v| has_truthy_flag(v, key))
        }
        Value::Array(arr) => arr.iter().any(|v| has_truthy_flag(v, key)),
        _ => false,
    }
}

fn has_walk_incomplete(value: &Value) -> bool {
    let Some(w) = value.get("walk_incomplete") else {
        return false;
    };
    match w {
        Value::Bool(b) => *b,
        Value::String(s) => !s.trim().is_empty(),
        _ => false,
    }
}

/// Minimal hook called from `mcp::process_request` on successful `handle_tool_call`.
pub fn record_completed_call(
    tool_name: &str,
    repo_path: Option<String>,
    latency: Duration,
    flags: McpPayloadFlags,
    envelope_response: &Value,
) {
    let is_error = envelope_response
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text_bytes = envelope_response
        .get("content")
        .and_then(|c| c.get(0))
        .and_then(|item| item.get("text"))
        .and_then(Value::as_str)
        .map_or(0, str::len);
    let error_msg = if is_error {
        envelope_response
            .get("content")
            .and_then(|c| c.get(0))
            .and_then(|item| item.get("text"))
            .and_then(Value::as_str)
    } else {
        None
    };
    let truncated = flags.truncated
        || envelope_response
            .get("structuredContent")
            .is_some_and(|sc| {
                sc.get("result_truncation").is_some() || has_truthy_flag(sc, "truncated")
            });

    let rec = McpCallInspector::global().record(
        tool_name,
        repo_path.clone(),
        latency,
        text_bytes,
        flags.payload_ok && !is_error,
        error_msg,
        flags.deadline_expired,
        flags.walk_incomplete,
        truncated,
    );
    maybe_persist_periodic_rollup(rec.seq, repo_path.as_deref());
}

/// Minimal hook called from `mcp::process_request` when `handle_tool_call` fails.
pub fn record_failed_call(
    tool_name: &str,
    repo_path: Option<String>,
    latency: Duration,
    error_message: &str,
) {
    let rec = McpCallInspector::global().record(
        tool_name,
        repo_path.clone(),
        latency,
        error_message.len(),
        false,
        Some(error_message),
        false,
        false,
        false,
    );
    maybe_persist_periodic_rollup(rec.seq, repo_path.as_deref());
}

/// Persists a `McpInspectorStats` rollup every 16 calls (and on the first call)
/// when `repo_path` points to a real repository directory.
fn maybe_persist_periodic_rollup(seq: u64, repo_path: Option<&str>) {
    if seq != 1 && !seq.is_multiple_of(16) {
        return;
    }
    let Some(repo) = repo_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    if !std::path::Path::new(repo).is_dir() {
        return;
    }
    let stats = McpCallInspector::global().stats();
    crate::ledger::session_correlation::persist_mcp_stats_rollup(repo, &stats, None, None);
}

/// Wire response for `cmd_mcp_inspector_stats`: live ring-buffer statistics
/// paired with historical persisted rollups from `session_correlation.sqlite`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpInspectorStatsResponse {
    pub live: McpInspectorStats,
    pub historical: Vec<crate::ledger::session_correlation::McpStatsRollup>,
}

/// Returns recent `waylode-mcp` tool invocations from the live ring buffer.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mcp_inspector_recent(
    tool_filter: Option<String>,
    limit: Option<usize>,
) -> Result<McpInspectorSnapshot, IpcError> {
    off_thread(move || Ok(McpCallInspector::global().snapshot(tool_filter.as_deref(), limit))).await
}

/// Returns live `McpInspectorStats` and historical persisted per-tool rollups
/// from `.devcouncil/session_correlation.sqlite`.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mcp_inspector_stats(
    repo_path: Option<String>,
    session_id: Option<String>,
    limit: Option<usize>,
) -> Result<McpInspectorStatsResponse, IpcError> {
    off_thread(move || {
        let live = McpCallInspector::global().stats();
        let cap = limit.unwrap_or(20).clamp(1, 200);
        let historical = if let Some(ref raw_repo) = repo_path {
            if let Ok(validated) = crate::engine::git_cli::validate_repo(raw_repo) {
                let repo_str = validated.to_string_lossy().into_owned();
                if live.total_recorded > 0 {
                    crate::ledger::session_correlation::persist_mcp_stats_rollup(
                        &repo_str,
                        &live,
                        session_id.as_deref(),
                        None,
                    );
                }
                crate::ledger::session_correlation::load_mcp_stats_rollups(
                    &repo_str,
                    session_id.as_deref(),
                    cap,
                )
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        Ok(McpInspectorStatsResponse { live, historical })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ring_buffer_evicts_oldest_at_capacity_and_filters_newest_first() {
        let insp = McpCallInspector::with_capacity(4);
        for i in 0..6 {
            insp.record(
                if i % 2 == 0 {
                    "waylode_insights"
                } else {
                    "devmap_impact"
                },
                Some("/tmp/repo".into()),
                Duration::from_millis(10 + i as u64),
                128 * (i + 1),
                i != 5,
                if i == 5 { Some("boom") } else { None },
                i == 3,
                i == 5,
                i == 4,
            );
        }

        let snap = insp.snapshot(None, None);
        assert_eq!(snap.total_recorded, 6);
        assert_eq!(snap.entries.len(), 4);
        // Oldest 2 (seq 1, 2) evicted; newest-first starts at seq 6.
        assert_eq!(snap.entries[0].seq, 6);
        assert_eq!(snap.entries[3].seq, 3);
        assert_eq!(snap.error_count, 1);
        assert_eq!(snap.truncated_count, 1);

        let filtered = insp.snapshot(Some("impact"), Some(10));
        assert_eq!(filtered.entries.len(), 2);
        assert!(filtered
            .entries
            .iter()
            .all(|e| e.tool_name == "devmap_impact"));

        let stats = insp.stats();
        assert_eq!(stats.retained, 4);
        assert_eq!(stats.deadline_expired_count, 1);
        assert_eq!(stats.walk_incomplete_count, 1);
        assert_eq!(stats.truncated_count, 1);
        assert_eq!(stats.by_tool.get("devmap_impact").unwrap().errors, 1);
    }

    #[test]
    fn extracts_nested_flags_and_scrubs_secrets_in_errors() {
        let payload = json!({
            "ok": true,
            "walk_incomplete": "cap_reached",
            "facets": {
                "sessions": { "ok": false, "deadline_expired": true, "truncated": true }
            }
        });
        let flags = extract_payload_flags(&payload);
        assert!(flags.payload_ok);
        assert!(flags.deadline_expired);
        assert!(flags.walk_incomplete);
        assert!(flags.truncated);

        let insp = McpCallInspector::with_capacity(8);
        let secret = format!("{}_{}", "ghp", "abcdefghijklmnopqrstuvwxyz0123456789");
        let rec = insp.record(
            "waylode_status",
            None,
            Duration::from_millis(5),
            42,
            false,
            Some(&format!("auth failed with {secret}")),
            false,
            false,
            false,
        );
        assert!(!rec.error.unwrap().contains(&secret));
    }
}
