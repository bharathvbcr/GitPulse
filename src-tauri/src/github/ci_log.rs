//! GitHub Actions job log parser and bounded LRU disk cache.
//!
//! Parses raw `gh run view --job <id> --log` output into step-grouped lines,
//! stripping ANSI escape sequences and control/bidi characters, extracting
//! optional leading ISO timestamps, and indexing likely error lines for direct
//! "Jump to first error" navigation. Completed job logs are cached on disk
//! keyed by `(repo_slug, run_id, job_id)` under a strict byte budget with LRU
//! eviction so reopening a completed job avoids another `gh` round-trip.

use crate::alerts::text::is_hidden;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum number of parsed log lines retained per job so multi-megabyte logs
/// stay responsive across IPC and virtualized rendering.
pub const MAX_LOG_LINES: usize = 50_000;

/// Maximum raw bytes stored for a single cached job log (16 MiB).
pub const MAX_SINGLE_LOG_BYTES: usize = 16 * 1024 * 1024;

/// Default total disk budget for the CI job log cache (64 MiB).
pub const DEFAULT_CACHE_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// One parsed line of a GitHub Actions job log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiLogLine {
    /// 1-indexed line number within the job log.
    pub line_number: u32,
    /// Optional leading ISO-8601 timestamp stripped from the raw line.
    pub timestamp: String,
    /// ANSI-stripped, control-sanitized line text.
    pub text: String,
    /// True when the line matches error/failure heuristics.
    pub is_error: bool,
    /// True when the line matches warning heuristics.
    pub is_warning: bool,
}

/// One step (or `##[group]` section) within a parsed job log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiLogStep {
    pub index: u32,
    pub name: String,
    /// 1-indexed first line number belonging to this step.
    pub start_line: u32,
    /// 1-indexed last line number belonging to this step.
    pub end_line: u32,
    pub error_count: u32,
    pub lines: Vec<CiLogLine>,
}

/// Parsed, step-grouped log payload returned by `cmd_github_run_log`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiJobLogReport {
    pub run_id: u64,
    pub job_id: u64,
    pub from_cache: bool,
    pub truncated: bool,
    pub total_lines: u32,
    /// 1-indexed line numbers of all detected error lines across the job.
    pub error_line_numbers: Vec<u32>,
    pub steps: Vec<CiLogStep>,
    pub error: Option<String>,
}

impl CiJobLogReport {
    pub fn failed(run_id: u64, job_id: u64, message: impl Into<String>) -> Self {
        Self {
            run_id,
            job_id,
            from_cache: false,
            truncated: false,
            total_lines: 0,
            error_line_numbers: Vec::new(),
            steps: Vec::new(),
            error: Some(message.into()),
        }
    }
}

/// Strips ANSI escape sequences (CSI, OSC, 2-byte ESC), `\r`, and hidden
/// control/bidi characters while preserving tabs and printable Unicode.
pub fn strip_ansi_and_control(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut cleaned = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == 0x1b {
            // ESC sequence
            if i + 1 < bytes.len() {
                match bytes[i + 1] {
                    b'[' => {
                        // CSI: ESC [ ... final byte 0x40..=0x7E
                        i += 2;
                        while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                            i += 1;
                        }
                        if i < bytes.len() {
                            i += 1;
                        }
                        continue;
                    }
                    b']' => {
                        // OSC: ESC ] ... (BEL or ST = ESC \)
                        i += 2;
                        while i < bytes.len() {
                            if bytes[i] == 0x07 {
                                i += 1;
                                break;
                            }
                            if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                                i += 2;
                                break;
                            }
                            i += 1;
                        }
                        continue;
                    }
                    _ => {
                        // 2-byte escape sequence
                        i += 2;
                        continue;
                    }
                }
            } else {
                i += 1;
                continue;
            }
        }

        // Decode next UTF-8 scalar
        let rest = &input[i..];
        let Some(ch) = rest.chars().next() else {
            break;
        };
        i += ch.len_utf8();

        if ch == '\r' {
            continue;
        }
        if ch == '\t' {
            cleaned.push('\t');
            continue;
        }
        if ch.is_control() || is_hidden(ch) {
            continue;
        }
        cleaned.push(ch);
    }

    cleaned
}

/// Splits an optional leading GitHub Actions ISO-8601 timestamp
/// (`YYYY-MM-DDTHH:MM:SS(.nnnnnnn)?Z `) from a cleaned log line.
///
/// Also handles `gh run view --log` prefix columns (`<job>\t<step>\t<ts> <msg>`)
/// when present.
fn split_prefix(line: &str) -> (Option<&str>, String, &str) {
    let mut rest = line;
    let mut step_hint: Option<&str> = None;

    // `gh run view --log` often formats lines as `<job>\t<step>\t<body...>`
    if let Some((_job_col, after_job)) = rest.split_once('\t') {
        if let Some((step_col, body)) = after_job.split_once('\t') {
            let trimmed_step = step_col.trim();
            if !trimmed_step.is_empty() && trimmed_step.len() <= 200 {
                step_hint = Some(trimmed_step);
                rest = body;
            }
        }
    }

    // Check for leading ISO timestamp: `2026-01-02T03:04:05.1234567Z `
    let b = rest.as_bytes();
    if b.len() >= 21
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b'T'
        && b[13] == b':'
        && b[16] == b':'
        && b[0..4].iter().all(|c| c.is_ascii_digit())
    {
        if let Some(space_idx) = rest.find(' ') {
            if space_idx >= 19 && space_idx <= 35 && rest.as_bytes()[space_idx - 1] == b'Z' {
                let ts = rest[..space_idx].to_string();
                return (step_hint, ts, &rest[space_idx + 1..]);
            }
        }
    }

    (step_hint, String::new(), rest)
}

/// Classifies a sanitized log line as `(is_error, is_warning)`.
pub fn classify_line(text: &str) -> (bool, bool) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return (false, false);
    }

    if trimmed.starts_with("##[error]") {
        return (true, false);
    }
    if trimmed.starts_with("##[warning]") {
        return (false, true);
    }

    let lower = trimmed.to_ascii_lowercase();

    let is_error = lower.starts_with("error:")
        || lower.starts_with("error[")
        || lower.starts_with("fatal:")
        || lower.starts_with("fail ")
        || lower.starts_with("failed:")
        || lower.contains(" ... failed")
        || lower.contains("panicked at ")
        || lower.contains("assertionerror")
        || (lower.contains("assertion ") && lower.contains(" failed"))
        || lower.contains("traceback (most recent call last)")
        || lower.contains("process completed with exit code ") && !lower.contains("exit code 0")
        || lower.contains("error: test failed")
        || lower.contains("command failed with exit code");

    if is_error {
        return (true, false);
    }

    let is_warning = lower.starts_with("warning:")
        || lower.starts_with("warning[")
        || lower.starts_with("warn ")
        || lower.starts_with("warn:");

    (false, is_warning)
}

/// Parses a raw GitHub Actions job log into step-grouped lines with ANSI
/// stripping and error-line indexing.
pub fn parse_job_log(raw: &str, run_id: u64, job_id: u64, from_cache: bool) -> CiJobLogReport {
    let mut steps: Vec<CiLogStep> = Vec::new();
    let mut error_line_numbers: Vec<u32> = Vec::new();
    let mut current_step_name = String::from("Job log");
    let mut current_lines: Vec<CiLogLine> = Vec::new();
    let mut current_error_count: u32 = 0;
    let mut line_number: u32 = 0;
    let mut truncated = false;

    let flush_step = |steps: &mut Vec<CiLogStep>,
                      name: &str,
                      lines: &mut Vec<CiLogLine>,
                      error_count: &mut u32| {
        if lines.is_empty() {
            return;
        }
        let start_line = lines.first().map(|l| l.line_number).unwrap_or(1);
        let end_line = lines.last().map(|l| l.line_number).unwrap_or(start_line);
        let index = steps.len() as u32;
        steps.push(CiLogStep {
            index,
            name: name.to_string(),
            start_line,
            end_line,
            error_count: *error_count,
            lines: std::mem::take(lines),
        });
        *error_count = 0;
    };

    for raw_line in raw.lines() {
        if (line_number as usize) >= MAX_LOG_LINES {
            truncated = true;
            break;
        }

        let cleaned = strip_ansi_and_control(raw_line);
        let (step_hint, timestamp, body) = split_prefix(&cleaned);
        let trimmed_body = body.trim();

        // Explicit `##[group]<name>` starts a new step section.
        if let Some(group_name) = trimmed_body.strip_prefix("##[group]") {
            flush_step(
                &mut steps,
                &current_step_name,
                &mut current_lines,
                &mut current_error_count,
            );
            let next_name = group_name.trim();
            current_step_name = if next_name.is_empty() {
                step_hint.unwrap_or("Step").to_string()
            } else {
                next_name.to_string()
            };
            continue;
        }

        if trimmed_body == "##[endgroup]" {
            flush_step(
                &mut steps,
                &current_step_name,
                &mut current_lines,
                &mut current_error_count,
            );
            current_step_name = String::from("Job log");
            continue;
        }

        // If `gh run view --log` provided a step column and it changed, start a new step.
        if let Some(hint) = step_hint {
            if hint != current_step_name {
                flush_step(
                    &mut steps,
                    &current_step_name,
                    &mut current_lines,
                    &mut current_error_count,
                );
                current_step_name = hint.to_string();
            }
        }

        line_number += 1;
        let (is_error, is_warning) = classify_line(body);
        if is_error {
            error_line_numbers.push(line_number);
            current_error_count += 1;
        }

        current_lines.push(CiLogLine {
            line_number,
            timestamp,
            text: body.to_string(),
            is_error,
            is_warning,
        });
    }

    flush_step(
        &mut steps,
        &current_step_name,
        &mut current_lines,
        &mut current_error_count,
    );

    CiJobLogReport {
        run_id,
        job_id,
        from_cache,
        truncated,
        total_lines: line_number,
        error_line_numbers,
        steps,
        error: None,
    }
}

/// Bounded LRU disk cache for completed CI job logs.
///
/// Keyed by `(repo_slug, run_id, job_id)`. Accesses bump a monotonic metadata
/// stamp (`mtime` + sidecar order) so the least-recently-used `.log` files are
/// evicted whenever total cache bytes exceed `max_bytes`.
#[derive(Debug, Clone)]
pub struct CiLogDiskCache {
    dir: PathBuf,
    max_bytes: u64,
}

impl CiLogDiskCache {
    pub fn new(dir: PathBuf, max_bytes: u64) -> Self {
        Self { dir, max_bytes }
    }

    /// Default cache directory inside the system temp/cache root.
    pub fn default_cache() -> Self {
        let base = std::env::temp_dir().join("waylode-ci-log-cache");
        Self::new(base, DEFAULT_CACHE_MAX_BYTES)
    }

    fn cache_file_path(&self, repo_slug: &str, run_id: u64, job_id: u64) -> PathBuf {
        let safe_slug: String = repo_slug
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .take(80)
            .collect();
        self.dir.join(format!("{safe_slug}_{run_id}_{job_id}.log"))
    }

    /// Reads a cached raw job log if present and marks it as recently used.
    pub fn get(&self, repo_slug: &str, run_id: u64, job_id: u64) -> Option<String> {
        let path = self.cache_file_path(repo_slug, run_id, job_id);
        let content = fs::read_to_string(&path).ok()?;
        // Touch the file's mtime so LRU eviction treats this entry as MRU.
        touch_file(&path);
        Some(content)
    }

    /// Writes a completed job's raw log atomically and evicts LRU entries
    /// until the cache directory fits within `self.max_bytes`.
    pub fn put(
        &self,
        repo_slug: &str,
        run_id: u64,
        job_id: u64,
        raw_log: &str,
    ) -> Result<(), String> {
        if self.max_bytes == 0 {
            return Ok(());
        }
        fs::create_dir_all(&self.dir)
            .map_err(|e| format!("could not create CI log cache dir: {e}"))?;

        let cap = (self.max_bytes as usize).min(MAX_SINGLE_LOG_BYTES);
        let slice = if raw_log.len() > cap {
            let mut cut = cap;
            while cut > 0 && !raw_log.is_char_boundary(cut) {
                cut -= 1;
            }
            &raw_log[..cut]
        } else {
            raw_log
        };

        let target = self.cache_file_path(repo_slug, run_id, job_id);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = self.dir.join(format!(
            ".tmp_{}_{}_{}.log",
            std::process::id(),
            nonce,
            job_id
        ));

        {
            let mut file = fs::File::create(&tmp)
                .map_err(|e| format!("could not create temp CI log cache file: {e}"))?;
            file.write_all(slice.as_bytes())
                .map_err(|e| format!("could not write CI log cache file: {e}"))?;
            let _ = file.sync_all();
        }
        fs::rename(&tmp, &target).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("could not commit CI log cache file: {e}")
        })?;
        touch_file(&target);

        self.evict_if_needed(&target);
        Ok(())
    }

    fn evict_if_needed(&self, keep: &Path) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };

        struct CacheEntry {
            path: PathBuf,
            size: u64,
            modified: SystemTime,
        }

        let mut files: Vec<CacheEntry> = Vec::new();
        let mut total_bytes: u64 = 0;

        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with(".tmp_") || !name.ends_with(".log") {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    let size = meta.len();
                    let modified = meta.modified().unwrap_or(UNIX_EPOCH);
                    total_bytes = total_bytes.saturating_add(size);
                    files.push(CacheEntry {
                        path,
                        size,
                        modified,
                    });
                }
            }
        }

        if total_bytes <= self.max_bytes {
            return;
        }

        // Oldest modified first (LRU)
        files.sort_by_key(|f| f.modified);

        for entry in files {
            if total_bytes <= self.max_bytes {
                break;
            }
            if entry.path == keep {
                continue;
            }
            if fs::remove_file(&entry.path).is_ok() {
                total_bytes = total_bytes.saturating_sub(entry.size);
            }
        }
    }
}

fn touch_file(path: &Path) {
    if let Ok(file) = fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn strips_ansi_csi_osc_and_control_chars() {
        let raw = "\x1b[31merror:\x1b[0m \x1b]8;;https://example.com\x07link\x1b]8;;\x07\u{202e}bidi\r\tok";
        let clean = strip_ansi_and_control(raw);
        assert_eq!(clean, "error: linkbidi\tok");
    }

    #[test]
    fn groups_lines_by_step_and_indexes_errors() {
        let raw = concat!(
            "2026-12-11T08:00:01.0000000Z ##[group]Checkout\n",
            "2026-12-11T08:00:02.0000000Z Cloning repository\n",
            "2026-12-11T08:00:03.0000000Z ##[endgroup]\n",
            "2026-12-11T08:00:04.0000000Z ##[group]Run cargo test --workspace\n",
            "2026-12-11T08:00:05.0000000Z test ci_log::tests::ok ... ok\n",
            "2026-12-11T08:00:06.0000000Z \x1b[31mtest ci_log::tests::panic ... FAILED\x1b[0m\n",
            "2026-12-11T08:00:07.0000000Z thread 'main' panicked at src/lib.rs:42:9:\n",
            "2026-12-11T08:00:08.0000000Z warning: unused variable\n",
            "2026-12-11T08:00:09.0000000Z ##[endgroup]\n",
        );

        let report = parse_job_log(raw, 100, 200, false);
        assert_eq!(report.run_id, 100);
        assert_eq!(report.job_id, 200);
        assert!(!report.from_cache);
        assert!(!report.truncated);
        assert_eq!(report.steps.len(), 2);
        assert_eq!(report.steps[0].name, "Checkout");
        assert_eq!(report.steps[0].lines.len(), 1);
        assert_eq!(report.steps[0].error_count, 0);

        assert_eq!(report.steps[1].name, "Run cargo test --workspace");
        assert_eq!(report.steps[1].lines.len(), 4);
        assert_eq!(report.steps[1].error_count, 2);
        assert_eq!(report.error_line_numbers, vec![3, 4]);
        assert!(report.steps[1].lines[1].is_error);
        assert!(report.steps[1].lines[2].is_error);
        assert!(report.steps[1].lines[3].is_warning);
        assert_eq!(
            report.steps[1].lines[1].timestamp,
            "2026-12-11T08:00:06.0000000Z"
        );
    }

    #[test]
    fn groups_tab_delimited_gh_run_view_log_columns() {
        let raw = concat!(
            "rust-tests\tCheckout\t2026-12-11T08:00:01Z Syncing\n",
            "rust-tests\tRun cargo test\t2026-12-11T08:00:02Z error: test failed\n",
        );
        let report = parse_job_log(raw, 10, 20, true);
        assert!(report.from_cache);
        assert_eq!(report.steps.len(), 2);
        assert_eq!(report.steps[0].name, "Checkout");
        assert_eq!(report.steps[1].name, "Run cargo test");
        assert_eq!(report.error_line_numbers, vec![2]);
    }

    #[test]
    fn disk_cache_hits_and_evicts_lru_entries_when_over_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = CiLogDiskCache::new(tmp.path().to_path_buf(), 120);

        let log_a = "a".repeat(50);
        let log_b = "b".repeat(50);
        let log_c = "c".repeat(50);

        cache.put("acme/gitpulse", 1, 10, &log_a).unwrap();
        thread::sleep(Duration::from_millis(15));
        cache.put("acme/gitpulse", 1, 20, &log_b).unwrap();
        thread::sleep(Duration::from_millis(15));

        // Access entry 10 so entry 20 becomes least-recently-used.
        assert_eq!(
            cache.get("acme/gitpulse", 1, 10).as_deref(),
            Some(log_a.as_str())
        );
        thread::sleep(Duration::from_millis(15));

        // Adding 50 more bytes pushes total to 150 > 120, evicting entry 20.
        cache.put("acme/gitpulse", 1, 30, &log_c).unwrap();

        assert_eq!(
            cache.get("acme/gitpulse", 1, 10).as_deref(),
            Some(log_a.as_str())
        );
        assert_eq!(
            cache.get("acme/gitpulse", 1, 30).as_deref(),
            Some(log_c.as_str())
        );
        assert_eq!(cache.get("acme/gitpulse", 1, 20), None);
    }
}
