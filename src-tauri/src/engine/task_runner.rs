//! Shared streaming task runner with structured progress events and cooperative
//! cancellation for long-running Git / Git LFS / submodule network operations.
//!
//! Modeled on [`crate::engine::git_writer::CloneProgress`] (stderr progress
//! streaming via [`ProcessObserver`]) and [`crate::engine::git_cli::hooks`]
//! (per-repository cancellation switches that stop the child's process group
//! and release `repo_mutation_lock` promptly).

use crate::engine::git_cli::git_observed;
use crate::engine::process::{OutputStream, ProcessObserver, MAX_OUTPUT_BYTES, NETWORK_TIMEOUT};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

/// Event name emitted to Tauri windows for streaming repository tasks.
pub const REPO_TASK_PROGRESS_EVENT: &str = "repo-task-progress";

/// Structured progress event emitted while a long-running repository task runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoTaskProgressEvent {
    pub operation_id: String,
    pub kind: String,
    pub phase: String,
    pub percent: Option<u8>,
    pub bytes_done: Option<u64>,
    pub bytes_total: Option<u64>,
    pub files_done: Option<u64>,
    pub files_total: Option<u64>,
    pub message: String,
    pub done: bool,
    pub cancelled: bool,
}

#[derive(Debug, Clone)]
struct TaskEntry {
    run_seq: u64,
    operation_id: String,
    flag: Arc<AtomicBool>,
}

#[derive(Default)]
struct TaskRegistry {
    next_seq: AtomicU64,
    runs: Mutex<HashMap<PathBuf, Vec<TaskEntry>>>,
}

fn registry() -> &'static TaskRegistry {
    static REGISTRY: OnceLock<TaskRegistry> = OnceLock::new();
    REGISTRY.get_or_init(TaskRegistry::default)
}

/// RAII guard registering an active streaming task for cooperative cancellation.
pub struct ActiveTaskGuard {
    repo: PathBuf,
    run_seq: u64,
    flag: Arc<AtomicBool>,
}

impl ActiveTaskGuard {
    pub fn enter(repo: &Path, operation_id: &str) -> Self {
        let reg = registry();
        let run_seq = reg.next_seq.fetch_add(1, Ordering::Relaxed);
        let flag = Arc::new(AtomicBool::new(false));
        reg.runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(repo.to_path_buf())
            .or_default()
            .push(TaskEntry {
                run_seq,
                operation_id: operation_id.to_string(),
                flag: flag.clone(),
            });
        Self {
            repo: repo.to_path_buf(),
            run_seq,
            flag,
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }
}

impl Drop for ActiveTaskGuard {
    fn drop(&mut self) {
        let mut runs = registry()
            .runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(list) = runs.get_mut(&self.repo) {
            list.retain(|entry| entry.run_seq != self.run_seq);
            if list.is_empty() {
                runs.remove(&self.repo);
            }
        }
    }
}

/// Signals cooperative cancellation for matching in-flight tasks in `repo`.
/// When `operation_id` is `None`, signals all active streaming tasks for `repo`.
/// Returns how many in-flight tasks were signalled.
pub fn cancel_task(repo: &Path, operation_id: Option<&str>) -> usize {
    let runs = registry()
        .runs
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let Some(list) = runs.get(repo) else {
        return 0;
    };
    let mut count = 0;
    for entry in list {
        if operation_id.is_none_or(|id| entry.operation_id == id) {
            entry.flag.store(true, Ordering::Relaxed);
            count += 1;
        }
    }
    count
}

/// Parsed progress snapshot from a single line of `git` or `git-lfs` output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedProgress {
    pub phase: String,
    pub percent: Option<u8>,
    pub bytes_done: Option<u64>,
    pub bytes_total: Option<u64>,
    pub files_done: Option<u64>,
    pub files_total: Option<u64>,
    pub message: String,
}

/// Parses a human-readable size token such as `264 MB`, `412.5 MiB`, `1.2 GB`,
/// `512 KB`, or `900 B` into approximate bytes.
fn parse_size_bytes(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let split_at = trimmed
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(trimmed.len());
    let num_str = trimmed[..split_at].trim();
    let unit = trimmed[split_at..].trim().to_ascii_uppercase();
    let value: f64 = num_str.parse().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let mult: f64 = match unit.as_str() {
        "" | "B" => 1.0,
        "K" | "KB" | "KIB" => 1024.0,
        "M" | "MB" | "MIB" => 1024.0 * 1024.0,
        "G" | "GB" | "GIB" => 1024.0 * 1024.0 * 1024.0,
        "T" | "TB" | "TIB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((value * mult).round() as u64)
}

/// Parses one line of `git` or `git-lfs` progress output into a structured
/// [`ParsedProgress`]. Returns `None` for non-progress lines.
pub fn parse_progress_line(line: &str) -> Option<ParsedProgress> {
    let trimmed = line.trim();
    let trimmed = trimmed.strip_prefix("remote:").map_or(trimmed, str::trim);
    if trimmed.is_empty()
        || ["fatal:", "error:", "warning:", "hint:"]
            .iter()
            .any(|prefix| trimmed.starts_with(prefix))
    {
        return None;
    }

    // Format 1: `Downloading LFS objects:  64% (14/22), 264 MB | 12 MB/s`
    // or `Filtering content:  50% (1/2), 12.00 MiB | 4.50 MiB/s`
    // or standard git: `Receiving objects:  45% (45/100), 12.00 MiB | 3.10 MiB/s`
    if let Some((phase_raw, rest)) = trimmed.split_once(':') {
        let phase = phase_raw.trim();
        if !phase.is_empty()
            && phase.len() <= 64
            && phase
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '-')
        {
            // Format 1b: `Git LFS: (14 of 22 files) 264.00 MB / 412.00 MB`
            if let Some(after_paren) = rest.trim().strip_prefix('(') {
                if let Some((files_part, size_part)) = after_paren.split_once(')') {
                    let (files_done, files_total) = parse_files_of(files_part);
                    let (bytes_done, bytes_total) = parse_bytes_ratio(size_part);
                    let percent = match (bytes_done, bytes_total) {
                        (Some(d), Some(t)) if t > 0 => Some(((d * 100) / t).min(100) as u8),
                        _ => match (files_done, files_total) {
                            (Some(d), Some(t)) if t > 0 => Some(((d * 100) / t).min(100) as u8),
                            _ => None,
                        },
                    };
                    return Some(ParsedProgress {
                        phase: phase.to_string(),
                        percent,
                        bytes_done,
                        bytes_total,
                        files_done,
                        files_total,
                        message: trimmed.to_string(),
                    });
                }
            }

            let percent = rest
                .split_once('%')
                .and_then(|(num, _)| num.trim().parse::<u8>().ok().filter(|n| *n <= 100));
            let (files_done, files_total) = rest
                .split_once('(')
                .and_then(|(_, after)| after.split_once(')'))
                .map(|(inside, _)| parse_slash_pair(inside))
                .unwrap_or((None, None));
            let bytes_done = rest
                .split_once("),")
                .map(|(_, after)| after.split('|').next().unwrap_or(after))
                .and_then(parse_size_bytes);

            if percent.is_some() || files_total.is_some() || bytes_done.is_some() {
                return Some(ParsedProgress {
                    phase: phase.to_string(),
                    percent,
                    bytes_done,
                    bytes_total: None,
                    files_done,
                    files_total,
                    message: trimmed.to_string(),
                });
            }
        }
    }

    // Format 2: `Cloning into 'vendor/lib'...` or `Submodule path 'vendor/lib': checked out ...`
    if trimmed.starts_with("Cloning into") || trimmed.starts_with("Submodule ") {
        return Some(ParsedProgress {
            phase: if trimmed.starts_with("Cloning into") {
                "Cloning".to_string()
            } else {
                "Submodule".to_string()
            },
            percent: None,
            bytes_done: None,
            bytes_total: None,
            files_done: None,
            files_total: None,
            message: trimmed.to_string(),
        });
    }

    None
}

fn parse_slash_pair(text: &str) -> (Option<u64>, Option<u64>) {
    let Some((a, b)) = text.split_once('/') else {
        return (None, None);
    };
    let done = a.trim().parse::<u64>().ok();
    let total = b
        .trim()
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<u64>().ok());
    (done, total)
}

fn parse_files_of(text: &str) -> (Option<u64>, Option<u64>) {
    let Some((a, b)) = text.split_once(" of ") else {
        return parse_slash_pair(text);
    };
    let done = a.trim().parse::<u64>().ok();
    let total = b
        .trim()
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<u64>().ok());
    (done, total)
}

fn parse_bytes_ratio(text: &str) -> (Option<u64>, Option<u64>) {
    let Some((a, b)) = text.split_once('/') else {
        return (parse_size_bytes(text), None);
    };
    let done = parse_size_bytes(a);
    let total = parse_size_bytes(b.split(',').next().unwrap_or(b));
    (done, total)
}

struct StreamingTaskObserver<'a> {
    operation_id: String,
    kind: String,
    cancel_flag: Arc<AtomicBool>,
    pending_stdout: Vec<u8>,
    pending_stderr: Vec<u8>,
    last_message: Option<String>,
    on_progress: &'a mut dyn FnMut(&RepoTaskProgressEvent),
}

impl StreamingTaskObserver<'_> {
    const MAX_PENDING: usize = 4096;

    fn flush_line(&mut self, line: &str) {
        if let Some(parsed) = parse_progress_line(line) {
            if self.last_message.as_deref() != Some(parsed.message.as_str()) {
                self.last_message = Some(parsed.message.clone());
                let event = RepoTaskProgressEvent {
                    operation_id: self.operation_id.clone(),
                    kind: self.kind.clone(),
                    phase: parsed.phase,
                    percent: parsed.percent,
                    bytes_done: parsed.bytes_done,
                    bytes_total: parsed.bytes_total,
                    files_done: parsed.files_done,
                    files_total: parsed.files_total,
                    message: parsed.message,
                    done: false,
                    cancelled: false,
                };
                (self.on_progress)(&event);
            }
        }
    }
}

impl ProcessObserver for StreamingTaskObserver<'_> {
    fn cancelled(&self) -> bool {
        self.cancel_flag.load(Ordering::Relaxed)
    }

    fn output(&mut self, stream: OutputStream, bytes: &[u8]) {
        for &byte in bytes {
            let pending = match stream {
                OutputStream::Stdout => &mut self.pending_stdout,
                OutputStream::Stderr => &mut self.pending_stderr,
            };
            if byte == b'\r' || byte == b'\n' {
                let line = String::from_utf8_lossy(pending).into_owned();
                pending.clear();
                self.flush_line(&line);
            } else if pending.len() < Self::MAX_PENDING {
                pending.push(byte);
            }
        }
    }
}

/// Runs a git command in `repo` with streamed progress events and cooperative
/// cancellation registered under `(repo, operation_id)`.
///
/// The caller is responsible for holding `repo_mutation_lock` and running
/// `guard(...)` against the exact same argv before calling this function.
pub fn run_git_streaming(
    repo: &Path,
    args: &[&str],
    kind: &str,
    operation_id: Option<&str>,
    timeout: Option<Duration>,
    on_progress: &mut dyn FnMut(&RepoTaskProgressEvent),
) -> Result<String, CommandError> {
    let op_id = operation_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| {
            let seq = registry().next_seq.fetch_add(1, Ordering::Relaxed);
            format!("{kind}-{seq}")
        });
    let guard = ActiveTaskGuard::enter(repo, &op_id);
    let cancel_flag = guard.flag.clone();

    let start_event = RepoTaskProgressEvent {
        operation_id: op_id.clone(),
        kind: kind.to_string(),
        phase: "Starting".to_string(),
        percent: Some(0),
        bytes_done: None,
        bytes_total: None,
        files_done: None,
        files_total: None,
        message: format!("Running git {}", args.join(" ")),
        done: false,
        cancelled: false,
    };
    on_progress(&start_event);

    let mut observer = StreamingTaskObserver {
        operation_id: op_id.clone(),
        kind: kind.to_string(),
        cancel_flag,
        pending_stdout: Vec::new(),
        pending_stderr: Vec::new(),
        last_message: None,
        on_progress,
    };

    let run = git_observed(
        repo,
        args,
        timeout.unwrap_or(NETWORK_TIMEOUT),
        MAX_OUTPUT_BYTES,
        &mut observer,
    )?;

    let was_cancelled = run.cancelled || guard.is_cancelled();
    if was_cancelled {
        let cancelled_event = RepoTaskProgressEvent {
            operation_id: op_id,
            kind: kind.to_string(),
            phase: "Cancelled".to_string(),
            percent: None,
            bytes_done: None,
            bytes_total: None,
            files_done: None,
            files_total: None,
            message: "Operation cancelled".to_string(),
            done: true,
            cancelled: true,
        };
        (observer.on_progress)(&cancelled_event);
        return Err("Operation was cancelled".into());
    }

    let finish_event = RepoTaskProgressEvent {
        operation_id: op_id,
        kind: kind.to_string(),
        phase: if run.success { "Complete" } else { "Failed" }.to_string(),
        percent: run.success.then_some(100),
        bytes_done: None,
        bytes_total: None,
        files_done: None,
        files_total: None,
        message: if run.success {
            "Completed".to_string()
        } else {
            "Command failed".to_string()
        },
        done: true,
        cancelled: false,
    };
    (observer.on_progress)(&finish_event);

    if !run.success {
        let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&run.stdout).trim().to_string();
        let detail = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("git command failed with status {}", run.status_code)
        };
        return Err(detail.into());
    }

    Ok(String::from_utf8_lossy(&run.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lfs_downloading_progress_line() {
        let parsed = parse_progress_line("Downloading LFS objects:  64% (14/22), 264 MB | 12 MB/s")
            .expect("should parse LFS progress");
        assert_eq!(parsed.phase, "Downloading LFS objects");
        assert_eq!(parsed.percent, Some(64));
        assert_eq!(parsed.files_done, Some(14));
        assert_eq!(parsed.files_total, Some(22));
        assert_eq!(parsed.bytes_done, Some(264 * 1024 * 1024));
    }

    #[test]
    fn parses_git_lfs_ratio_progress_line() {
        let parsed = parse_progress_line("Git LFS: (14 of 22 files) 264.00 MB / 412.00 MB")
            .expect("should parse Git LFS ratio");
        assert_eq!(parsed.phase, "Git LFS");
        assert_eq!(parsed.files_done, Some(14));
        assert_eq!(parsed.files_total, Some(22));
        assert_eq!(parsed.bytes_done, Some(264 * 1024 * 1024));
        assert_eq!(parsed.bytes_total, Some(412 * 1024 * 1024));
        assert_eq!(parsed.percent, Some(64));
    }

    #[test]
    fn parses_standard_git_progress_line() {
        let parsed =
            parse_progress_line("remote: Receiving objects:  45% (45/100), 12 MiB | 3 MiB/s")
                .expect("should parse git progress");
        assert_eq!(parsed.phase, "Receiving objects");
        assert_eq!(parsed.percent, Some(45));
        assert_eq!(parsed.files_done, Some(45));
        assert_eq!(parsed.files_total, Some(100));
    }

    #[test]
    fn ignores_error_and_empty_lines() {
        assert!(parse_progress_line("").is_none());
        assert!(parse_progress_line("fatal: repository not found").is_none());
        assert!(parse_progress_line("error: failed to push").is_none());
    }

    #[test]
    fn cancellation_registry_signals_and_cleans_up_on_drop() {
        let repo = PathBuf::from("/tmp/waylode-test-cancel-registry");
        assert_eq!(cancel_task(&repo, Some("op-1")), 0);
        {
            let guard = ActiveTaskGuard::enter(&repo, "op-1");
            assert!(!guard.is_cancelled());
            assert_eq!(cancel_task(&repo, Some("op-other")), 0);
            assert!(!guard.is_cancelled());
            assert_eq!(cancel_task(&repo, Some("op-1")), 1);
            assert!(guard.is_cancelled());
        }
        // Guard dropped: registry entry must be cleaned up.
        assert_eq!(cancel_task(&repo, Some("op-1")), 0);
    }
}
