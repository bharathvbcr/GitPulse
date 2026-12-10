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
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Bounded capacity of the live MCP Call Inspector ring buffer.
pub const DEFAULT_INSPECTOR_CAPACITY: usize = 512;
/// Default number of recent records returned when `limit` is omitted.
pub const DEFAULT_INSPECTOR_LIMIT: usize = 100;
/// Line-count threshold above which `mcp_inspector.ndjson` is compacted back to
/// [`DEFAULT_INSPECTOR_CAPACITY`] newest lines.
pub const DEFAULT_COMPACT_THRESHOLD: usize = 1024;
/// Shared NDJSON ring file name stored under [`crate::tool_config::default_cache_dir`].
pub const INSPECTOR_LOG_FILENAME: &str = "mcp_inspector.ndjson";

const LOCK_FILENAME_SUFFIX: &str = ".lock";
const LOCK_RETRY_WINDOW: Duration = Duration::from_millis(25);
const LOCK_RETRY_SLEEP: Duration = Duration::from_millis(2);
static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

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

/// Thread-safe bounded ring buffer for MCP tool call telemetry, optionally
/// bridged across `waylode-mcp` and the Tauri GUI via an NDJSON ring file.
pub struct McpCallInspector {
    seq: AtomicU64,
    state: Mutex<RingState>,
    storage_path: Option<PathBuf>,
    compact_threshold: usize,
}

impl McpCallInspector {
    /// Creates an in-memory ring buffer retaining at most `capacity` (minimum 1) entries.
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            seq: AtomicU64::new(1),
            state: Mutex::new(RingState {
                capacity: cap,
                total_recorded: 0,
                entries: VecDeque::with_capacity(cap),
            }),
            storage_path: None,
            compact_threshold: (cap.saturating_mul(2)).max(cap + 1),
        }
    }

    /// Creates a ring buffer backed by an append-only NDJSON file at `storage_path`.
    ///
    /// Records are appended as redacted JSON lines and compacted back to `capacity`
    /// newest lines once the file exceeds `compact_threshold` (defaults to `2 * capacity`,
    /// which is 1,024 lines for [`DEFAULT_INSPECTOR_CAPACITY`]).
    pub fn with_storage(capacity: usize, storage_path: PathBuf) -> Self {
        let cap = capacity.max(1);
        let compact_threshold = if cap == DEFAULT_INSPECTOR_CAPACITY {
            DEFAULT_COMPACT_THRESHOLD
        } else {
            (cap.saturating_mul(2)).max(cap + 1)
        };
        Self {
            seq: AtomicU64::new(1),
            state: Mutex::new(RingState {
                capacity: cap,
                total_recorded: 0,
                entries: VecDeque::with_capacity(cap),
            }),
            storage_path: Some(storage_path),
            compact_threshold,
        }
    }

    /// Resolves the shared `mcp_inspector.ndjson` path inside [`crate::tool_config::default_cache_dir`].
    pub fn default_log_path() -> Option<PathBuf> {
        crate::tool_config::default_cache_dir().map(|dir| dir.join(INSPECTOR_LOG_FILENAME))
    }

    /// Process-wide singleton ring buffer (512-entry capacity) bridged via the
    /// shared cache-directory NDJSON file when available.
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<McpCallInspector> = OnceLock::new();
        GLOBAL.get_or_init(|| match Self::default_log_path() {
            Some(path) => Self::with_storage(DEFAULT_INSPECTOR_CAPACITY, path),
            None => Self::with_capacity(DEFAULT_INSPECTOR_CAPACITY),
        })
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

        let capacity = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.entries.len() >= guard.capacity {
                guard.entries.pop_front();
            }
            guard.total_recorded += 1;
            guard.entries.push_back(record.clone());
            guard.capacity
        };

        // Best-effort NDJSON append: never fail or block MCP responses on file I/O errors.
        if let Some(ref path) = self.storage_path {
            let _ =
                append_record_and_maybe_compact(path, &record, self.compact_threshold, capacity);
        }

        record
    }

    /// Loads retained entries from the shared NDJSON file tail when available,
    /// falling back to the in-memory ring buffer if the file is absent or unreadable.
    fn load_entries(&self) -> (usize, VecDeque<McpCallRecord>) {
        if let Some(ref path) = self.storage_path {
            let capacity = {
                let guard = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.capacity
            };
            if let Ok((file_total, file_entries)) = read_records_from_ndjson(path, capacity) {
                let mem_total = {
                    let guard = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.total_recorded
                };
                return (file_total.max(mem_total), file_entries);
            }
        }

        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.total_recorded, guard.entries.clone())
    }

    /// Queries recent calls newest-first, optionally filtered by `tool_filter`
    /// (case-insensitive substring match) and capped at `limit`.
    pub fn snapshot(
        &self,
        tool_filter: Option<&str>,
        limit: Option<usize>,
    ) -> McpInspectorSnapshot {
        let (total_recorded, entries_buf) = self.load_entries();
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

        for rec in entries_buf.iter().rev() {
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
            total_recorded,
            error_count,
            truncated_count,
            entries,
        }
    }

    /// Computes summary latency & flag statistics across retained entries.
    pub fn stats(&self) -> McpInspectorStats {
        let (total_recorded, entries_buf) = self.load_entries();
        let retained = entries_buf.len();
        let mut error_count = 0usize;
        let mut deadline_expired_count = 0usize;
        let mut walk_incomplete_count = 0usize;
        let mut truncated_count = 0usize;
        let mut total_latency: u64 = 0;
        let mut total_payload_bytes = 0usize;
        let mut latencies: Vec<u64> = Vec::with_capacity(retained);
        let mut by_tool: BTreeMap<String, ToolInspectorStats> = BTreeMap::new();

        for rec in &entries_buf {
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
            total_recorded,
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

fn lock_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(LOCK_FILENAME_SUFFIX);
    PathBuf::from(os)
}

fn tmp_path_for(path: &Path) -> PathBuf {
    let n = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut os = path.as_os_str().to_os_string();
    os.push(format!(".tmp.{}.{n}", std::process::id()));
    PathBuf::from(os)
}

fn acquire_file_lock(lock_path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    let deadline = Instant::now() + LOCK_RETRY_WINDOW;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(LOCK_RETRY_SLEEP);
            }
            Err(fs::TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "mcp inspector lock busy",
                ));
            }
            Err(fs::TryLockError::Error(err)) => return Err(err),
        }
    }
}

fn count_newlines(path: &Path) -> io::Result<usize> {
    let mut file = File::open(path)?;
    let mut buf = [0u8; 8192];
    let mut count = 0usize;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        count += buf[..n].iter().filter(|&&b| b == b'\n').count();
    }
    Ok(count)
}

fn compact_ndjson_locked(path: &Path, retain_lines: usize) -> io::Result<()> {
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut tail: VecDeque<String> = VecDeque::with_capacity(retain_lines);
    let mut raw = Vec::new();
    loop {
        raw.clear();
        let n = reader.read_until(b'\n', &mut raw)?;
        if n == 0 {
            break;
        }
        let Ok(line) = std::str::from_utf8(&raw) else {
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if tail.len() >= retain_lines {
            tail.pop_front();
        }
        tail.push_back(trimmed.to_string());
    }

    let tmp_path = tmp_path_for(path);
    let write_res = (|| -> io::Result<()> {
        let tmp_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        let mut writer = BufWriter::new(tmp_file);
        for line in &tail {
            writer.write_all(line.as_bytes())?;
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

fn append_record_and_maybe_compact(
    path: &Path,
    record: &McpCallRecord,
    compact_threshold: usize,
    retain_lines: usize,
) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let _lock = acquire_file_lock(&lock_path_for(path))?;

    let mut encoded = serde_json::to_string(record).map_err(io::Error::other)?;
    encoded.push('\n');

    {
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        file.write_all(encoded.as_bytes())?;
        file.flush()?;
    }

    if count_newlines(path)? > compact_threshold {
        compact_ndjson_locked(path, retain_lines)?;
    }
    Ok(())
}

fn read_records_from_ndjson(
    path: &Path,
    capacity: usize,
) -> io::Result<(usize, VecDeque<McpCallRecord>)> {
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut entries: VecDeque<McpCallRecord> = VecDeque::with_capacity(capacity);
    let mut total_parsed = 0usize;
    let mut raw = Vec::new();
    loop {
        raw.clear();
        let n = reader.read_until(b'\n', &mut raw)?;
        if n == 0 {
            break;
        }
        let Ok(line) = std::str::from_utf8(&raw) else {
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<McpCallRecord>(trimmed) else {
            continue;
        };
        total_parsed += 1;
        if entries.len() >= capacity {
            entries.pop_front();
        }
        entries.push_back(record);
    }
    Ok((total_parsed, entries))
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

    McpCallInspector::global().record(
        tool_name,
        repo_path,
        latency,
        text_bytes,
        flags.payload_ok && !is_error,
        error_msg,
        flags.deadline_expired,
        flags.walk_incomplete,
        truncated,
    );
}

/// Minimal hook called from `mcp::process_request` when `handle_tool_call` fails.
pub fn record_failed_call(
    tool_name: &str,
    repo_path: Option<String>,
    latency: Duration,
    error_message: &str,
) {
    McpCallInspector::global().record(
        tool_name,
        repo_path,
        latency,
        error_message.len(),
        false,
        Some(error_message),
        false,
        false,
        false,
    );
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

/// Returns aggregate latency and per-tool statistics from the live MCP Call Inspector.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mcp_inspector_stats() -> Result<McpInspectorStats, IpcError> {
    off_thread(|| Ok(McpCallInspector::global().stats())).await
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

    #[test]
    fn ndjson_append_bridges_across_inspector_instances_and_redacts_secrets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(INSPECTOR_LOG_FILENAME);

        let writer = McpCallInspector::with_storage(DEFAULT_INSPECTOR_CAPACITY, path.clone());
        let secret = format!("{}_{}", "ghp", "abcdefghijklmnopqrstuvwxyz0123456789");
        writer.record(
            "waylode_insights",
            Some(format!("/tmp/repo/{secret}")),
            Duration::from_millis(42),
            512,
            false,
            Some(&format!("token leak {secret}")),
            true,
            false,
            true,
        );
        writer.record(
            "devmap_impact",
            Some("/tmp/repo".into()),
            Duration::from_millis(18),
            256,
            true,
            None,
            false,
            true,
            false,
        );

        let disk = fs::read_to_string(&path).expect("read ndjson");
        assert_eq!(disk.lines().count(), 2);
        assert!(
            !disk.contains(&secret),
            "raw secret must never be written to NDJSON"
        );

        // A separate reader instance (simulating the Tauri GUI process) sees both records.
        let reader = McpCallInspector::with_storage(DEFAULT_INSPECTOR_CAPACITY, path);
        let snap = reader.snapshot(None, Some(10));
        assert_eq!(snap.total_recorded, 2);
        assert_eq!(snap.entries.len(), 2);
        assert_eq!(snap.entries[0].tool_name, "devmap_impact");
        assert_eq!(snap.entries[1].tool_name, "waylode_insights");
        assert_eq!(snap.error_count, 1);
        assert_eq!(snap.truncated_count, 1);

        let stats = reader.stats();
        assert_eq!(stats.retained, 2);
        assert_eq!(stats.error_count, 1);
        assert_eq!(stats.deadline_expired_count, 1);
        assert_eq!(stats.walk_incomplete_count, 1);
        assert_eq!(stats.truncated_count, 1);
        assert_eq!(stats.avg_latency_ms, 30);
        assert_eq!(stats.p95_latency_ms, 42);
        assert_eq!(stats.by_tool.get("waylode_insights").unwrap().errors, 1);
        assert_eq!(stats.by_tool.get("devmap_impact").unwrap().calls, 1);
    }

    #[test]
    fn ndjson_compacts_at_1024_lines_retaining_newest_512() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(INSPECTOR_LOG_FILENAME);

        let writer = McpCallInspector::with_storage(DEFAULT_INSPECTOR_CAPACITY, path.clone());
        // Write 1,024 lines: should not compact yet.
        for i in 0..DEFAULT_COMPACT_THRESHOLD {
            writer.record(
                "waylode_status",
                None,
                Duration::from_millis(i as u64),
                64,
                true,
                None,
                false,
                false,
                false,
            );
        }
        assert_eq!(
            fs::read_to_string(&path).expect("read").lines().count(),
            DEFAULT_COMPACT_THRESHOLD
        );

        // The 1,025th line exceeds 1,024 and triggers compaction to 512 newest lines.
        writer.record(
            "waylode_status",
            None,
            Duration::from_millis(1024),
            64,
            true,
            None,
            false,
            false,
            false,
        );
        let after = fs::read_to_string(&path).expect("read compacted");
        assert_eq!(after.lines().count(), DEFAULT_INSPECTOR_CAPACITY);

        let reader = McpCallInspector::with_storage(DEFAULT_INSPECTOR_CAPACITY, path);
        let snap = reader.snapshot(None, Some(DEFAULT_INSPECTOR_CAPACITY));
        assert_eq!(snap.entries.len(), DEFAULT_INSPECTOR_CAPACITY);
        assert_eq!(snap.entries.first().unwrap().seq, 1025);
        assert_eq!(
            snap.entries.last().unwrap().seq,
            (1025 - DEFAULT_INSPECTOR_CAPACITY + 1) as u64
        );
    }

    #[test]
    fn ndjson_reader_skips_malformed_and_incomplete_lines() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(INSPECTOR_LOG_FILENAME);

        let valid = McpCallRecord {
            seq: 7,
            timestamp: "2026-12-10T00:00:00Z".into(),
            tool_name: "devmap_search".into(),
            repo_path: Some("/tmp/repo".into()),
            latency_ms: 25,
            payload_bytes: 128,
            ok: true,
            error: None,
            deadline_expired: false,
            walk_incomplete: false,
            truncated: false,
        };
        let valid_line = serde_json::to_string(&valid).expect("serialize");
        let content =
            format!("not json at all\n\n{valid_line}\n{{\"seq\":8,\"tool_name\":\"truncated_line");
        fs::write(&path, content).expect("write fixture");

        let reader = McpCallInspector::with_storage(DEFAULT_INSPECTOR_CAPACITY, path);
        let snap = reader.snapshot(None, Some(10));
        assert_eq!(snap.entries.len(), 1);
        assert_eq!(snap.entries[0].seq, 7);
        assert_eq!(snap.entries[0].tool_name, "devmap_search");

        let stats = reader.stats();
        assert_eq!(stats.retained, 1);
        assert_eq!(stats.avg_latency_ms, 25);
    }
}
