//! Shared snapshot admission and pre-restore secret gate.
//!
//! Every hidden snapshot workflow (op snapshots, turn checkpoints, handoff
//! snapshots, land proposals) and every restore path calls through this module
//! so all gates enforce the single vendored `dc_redact::find_secret` table via
//! [`Tally`], with bounded per-file size, total byte budget, and wall-clock
//! time limit. Every skip or read failure is recorded in [`Tally`] and fails
//! closed. Refusal messages report only paths, line numbers, rule names, and
//! skip reasons — never secret values or matched lines.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::engine::git_cli::{git_captured, git_captured_with_stdin};
use crate::engine::object_quarantine::ObjectQuarantine;
use crate::engine::process::BoundedRun;

use super::{note_scan_completed, parse_raw, SkipReason, Tally};

/// Default largest single file or blob scanned before failing closed with
/// [`SkipReason::Oversized`].
pub const DEFAULT_MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Default total bytes scanned across one snapshot or restore gate before
/// failing closed with [`SkipReason::BudgetExhausted`].
pub const DEFAULT_MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
/// Default wall-clock time budget for one snapshot or restore gate.
pub const DEFAULT_TIME_BUDGET: Duration = Duration::from_secs(20);
/// Maximum bytes requested in one `git cat-file --batch` invocation (kept well
/// below the process runner's 64 MiB stdout cap).
const CAT_FILE_BATCH_CHUNK_BYTES: u64 = 32 * 1024 * 1024;

/// Bounds enforced by one snapshot or restore scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotScanBudget {
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub time_budget: Duration,
}

impl Default for SnapshotScanBudget {
    fn default() -> Self {
        Self {
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
            time_budget: DEFAULT_TIME_BUDGET,
        }
    }
}

/// Verdict of a snapshot admission or pre-restore secret scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotGateReport {
    pub tally: Tally,
    pub duration_ms: u64,
}

impl SnapshotGateReport {
    /// Clean only when zero secrets matched and zero inputs were skipped.
    pub fn is_clean(&self) -> bool {
        self.tally.is_clean()
    }

    /// Formats an actionable refusal naming only paths, 1-based line numbers,
    /// `dc_redact` rule names, and skip reasons — never secret values.
    pub fn format_refusal(&self, context: &str) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.tally.hits_total > 0 {
            let mut sample: Vec<String> = self
                .tally
                .hits
                .iter()
                .take(5)
                .map(|h| format!("{}:{} ({})", h.path, h.line, h.rule))
                .collect();
            if self.tally.hits_total as usize > sample.len() {
                sample.push(format!(
                    "+{} more",
                    self.tally.hits_total as usize - sample.len()
                ));
            }
            parts.push(format!(
                "{} potential secret hit(s): {}",
                self.tally.hits_total,
                sample.join(", ")
            ));
        }
        if self.tally.skipped_total > 0 {
            let mut sample: Vec<String> = self
                .tally
                .skipped
                .iter()
                .take(5)
                .map(|s| format!("{} ({})", s.path, s.reason.describe()))
                .collect();
            if self.tally.skipped_total as usize > sample.len() {
                sample.push(format!(
                    "+{} more",
                    self.tally.skipped_total as usize - sample.len()
                ));
            }
            parts.push(format!(
                "{} unscanned input(s): {}",
                self.tally.skipped_total,
                sample.join(", ")
            ));
        }
        if parts.is_empty() {
            format!("{context} blocked by secret gate")
        } else {
            format!("{context} blocked by secret gate: {}", parts.join("; "))
        }
    }
}

/// Scans in-memory `(path, bytes)` slices under `budget`.
pub fn scan_memory_files(
    files: &[(&str, &[u8])],
    budget: &SnapshotScanBudget,
) -> SnapshotGateReport {
    let started = Instant::now();
    let mut tally = Tally::default();
    let mut total_bytes: u64 = 0;

    for &(path, bytes) in files {
        let len = bytes.len() as u64;
        if started.elapsed() > budget.time_budget {
            tally.skip(path, SkipReason::TimeLimit, Some(len));
            continue;
        }
        if len > budget.max_file_bytes {
            tally.skip(path, SkipReason::Oversized, Some(len));
            continue;
        }
        if total_bytes.saturating_add(len) > budget.max_total_bytes {
            tally.skip(path, SkipReason::BudgetExhausted, Some(len));
            continue;
        }
        total_bytes = total_bytes.saturating_add(len);
        tally.scan_blob(path, bytes);
    }

    note_scan_completed();
    SnapshotGateReport {
        tally,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }
}

/// Reads at most `limit` bytes of a regular file without blocking on FIFOs or
/// following symlinks. Returns `Ok(None)` when the file exceeds `limit`.
fn read_regular_bounded(path: &Path, limit: u64) -> std::io::Result<Option<Vec<u8>>> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= limit).then_some(bytes))
}

/// Scans repo-relative worktree file paths on disk under `budget`.
///
/// Paths that do not exist on disk (e.g. deleted tracked files) are ignored
/// because deletions introduce no secret bytes. Unreadable, special, oversized,
/// over-budget, or timed-out files are recorded as typed skips so callers fail
/// closed.
pub fn scan_worktree_paths(
    repo: &Path,
    paths: &[String],
    budget: &SnapshotScanBudget,
) -> SnapshotGateReport {
    let started = Instant::now();
    let mut tally = Tally::default();
    let mut total_bytes: u64 = 0;

    for path in paths {
        if started.elapsed() > budget.time_budget {
            tally.skip(path, SkipReason::TimeLimit, None);
            continue;
        }
        let full = repo.join(path);
        let meta = match std::fs::symlink_metadata(&full) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                tally.skip(path, SkipReason::Unreadable, None);
                continue;
            }
        };
        let ft = meta.file_type();
        if ft.is_symlink() {
            match std::fs::read_link(&full) {
                Ok(target) => {
                    let bytes = target.to_string_lossy().into_owned().into_bytes();
                    let len = bytes.len() as u64;
                    if len > budget.max_file_bytes {
                        tally.skip(path, SkipReason::Oversized, Some(len));
                        continue;
                    }
                    if total_bytes.saturating_add(len) > budget.max_total_bytes {
                        tally.skip(path, SkipReason::BudgetExhausted, Some(len));
                        continue;
                    }
                    total_bytes = total_bytes.saturating_add(len);
                    tally.scan_blob(path, &bytes);
                }
                Err(_) => tally.skip(path, SkipReason::Unreadable, None),
            }
            continue;
        }
        if !ft.is_file() {
            tally.skip(path, SkipReason::Unreadable, None);
            continue;
        }
        let stat_len = meta.len();
        if stat_len > budget.max_file_bytes {
            tally.skip(path, SkipReason::Oversized, Some(stat_len));
            continue;
        }
        if total_bytes.saturating_add(stat_len) > budget.max_total_bytes {
            tally.skip(path, SkipReason::BudgetExhausted, Some(stat_len));
            continue;
        }
        match read_regular_bounded(&full, budget.max_file_bytes) {
            Ok(Some(bytes)) => {
                let len = bytes.len() as u64;
                if total_bytes.saturating_add(len) > budget.max_total_bytes {
                    tally.skip(path, SkipReason::BudgetExhausted, Some(len));
                    continue;
                }
                total_bytes = total_bytes.saturating_add(len);
                tally.scan_blob(path, &bytes);
            }
            Ok(None) => tally.skip(path, SkipReason::Oversized, Some(stat_len)),
            Err(_) => tally.skip(path, SkipReason::Unreadable, Some(stat_len)),
        }
    }

    note_scan_completed();
    SnapshotGateReport {
        tally,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }
}

fn run_git_maybe_quarantined(
    repo: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
    quarantine: Option<&ObjectQuarantine>,
    deadline: Instant,
) -> Result<BoundedRun, String> {
    if let Some(q) = quarantine {
        match stdin {
            Some(bytes) => q
                .run_with_stdin(repo, args, bytes, deadline)
                .map_err(|e| e.to_string()),
            None => q.run(repo, args, deadline).map_err(|e| e.to_string()),
        }
    } else {
        let run = match stdin {
            Some(bytes) => git_captured_with_stdin(repo, args, bytes),
            None => git_captured(repo, args),
        }
        .and_then(|r| r.require_complete("git"))
        .map_err(|e| e.into_message())?;
        Ok(run)
    }
}

/// Collects `(path, blob_oid)` pairs added or modified between `base_rev` and
/// `target_rev`.
fn collect_diff_tree_blobs(
    repo: &Path,
    base_rev: &str,
    target_rev: &str,
    quarantine: Option<&ObjectQuarantine>,
    deadline: Instant,
) -> Result<Vec<(String, String)>, String> {
    let run = run_git_maybe_quarantined(
        repo,
        &[
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--raw",
            "-z",
            "--no-abbrev",
            base_rev,
            target_rev,
        ],
        None,
        quarantine,
        deadline,
    )?;
    if !run.success {
        return Err("git diff-tree failed while enumerating snapshot blobs".into());
    }
    let entries = parse_raw(&run.stdout)
        .ok_or_else(|| "snapshot diff-tree output was not in the expected form".to_string())?;
    let mut blobs = Vec::new();
    for entry in entries {
        if entry.has_blob() {
            blobs.push((entry.path, entry.dst_oid));
        }
    }
    Ok(blobs)
}

/// Collects all `(path, blob_oid)` pairs in a tree-ish via `git ls-tree -r -z`.
fn collect_ls_tree_blobs(
    repo: &Path,
    tree_ish: &str,
    quarantine: Option<&ObjectQuarantine>,
    deadline: Instant,
) -> Result<Vec<(String, String)>, String> {
    let run = run_git_maybe_quarantined(
        repo,
        &["ls-tree", "-r", "-z", tree_ish],
        None,
        quarantine,
        deadline,
    )?;
    if !run.success {
        return Err("git ls-tree failed while enumerating tree blobs".into());
    }
    let mut blobs = Vec::new();
    for record in run.stdout.split(|b| *b == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab) = record.iter().position(|b| *b == b'\t') else {
            return Err("git ls-tree output was not in the expected form".into());
        };
        let header = std::str::from_utf8(&record[..tab])
            .map_err(|_| "git ls-tree header was not UTF-8".to_string())?;
        let path = String::from_utf8_lossy(&record[tab + 1..]).into_owned();
        let mut parts = header.split_whitespace();
        let mode = parts.next().unwrap_or("");
        let kind = parts.next().unwrap_or("");
        let oid = parts.next().unwrap_or("");
        if kind == "blob" && mode != "160000" && !oid.is_empty() {
            blobs.push((path, oid.to_string()));
        }
    }
    Ok(blobs)
}

fn rev_exists(
    repo: &Path,
    rev: &str,
    quarantine: Option<&ObjectQuarantine>,
    deadline: Instant,
) -> Result<bool, String> {
    let run = run_git_maybe_quarantined(
        repo,
        &["rev-parse", "--verify", "-q", rev],
        None,
        quarantine,
        deadline,
    )?;
    Ok(run.success)
}

/// Scans all blobs added or modified between `base_rev` and `target_rev`.
pub fn scan_diff_blobs(
    repo: &Path,
    base_rev: &str,
    target_rev: &str,
    quarantine: Option<&ObjectQuarantine>,
    budget: &SnapshotScanBudget,
) -> Result<SnapshotGateReport, String> {
    let started = Instant::now();
    let deadline = started + budget.time_budget;
    let blobs = collect_diff_tree_blobs(repo, base_rev, target_rev, quarantine, deadline)?;
    scan_git_blobs(repo, &blobs, quarantine, budget, started)
}

/// Scans all worktree, staged-index, and optional untracked blobs captured by
/// a `git stash create` commit `stash_oid` (either in `quarantine` or in the
/// repository ODB).
pub fn scan_stash_commit(
    repo: &Path,
    stash_oid: &str,
    quarantine: Option<&ObjectQuarantine>,
    budget: &SnapshotScanBudget,
) -> Result<SnapshotGateReport, String> {
    let started = Instant::now();
    let deadline = started + budget.time_budget;
    let base_parent = format!("{stash_oid}^1");
    let index_parent = format!("{stash_oid}^2");
    let untracked_parent = format!("{stash_oid}^3");

    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    for pair in collect_diff_tree_blobs(repo, &base_parent, stash_oid, quarantine, deadline)? {
        seen.insert(pair);
    }
    if rev_exists(repo, &index_parent, quarantine, deadline)? {
        for pair in
            collect_diff_tree_blobs(repo, &base_parent, &index_parent, quarantine, deadline)?
        {
            seen.insert(pair);
        }
    }
    if rev_exists(repo, &untracked_parent, quarantine, deadline)? {
        for pair in collect_ls_tree_blobs(repo, &untracked_parent, quarantine, deadline)? {
            seen.insert(pair);
        }
    }

    let blobs: Vec<(String, String)> = seen.into_iter().collect();
    scan_git_blobs(repo, &blobs, quarantine, budget, started)
}

/// Scans all blobs that restoring a turn checkpoint (`commit_oid`, `tree_oid`)
/// into `worktree` would materialize: the union of blobs differing from current
/// `HEAD` in `worktree` and blobs captured relative to `commit_oid^1`.
pub fn scan_checkpoint_restore(
    repo: &Path,
    worktree: &Path,
    commit_oid: &str,
    tree_oid: &str,
    budget: &SnapshotScanBudget,
) -> Result<SnapshotGateReport, String> {
    let started = Instant::now();
    let deadline = started + budget.time_budget;
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();

    if rev_exists(worktree, "HEAD^{commit}", None, deadline)? {
        for pair in collect_diff_tree_blobs(worktree, "HEAD", tree_oid, None, deadline)? {
            seen.insert(pair);
        }
    } else {
        for pair in collect_ls_tree_blobs(repo, tree_oid, None, deadline)? {
            seen.insert(pair);
        }
    }

    let parent_rev = format!("{commit_oid}^1");
    if rev_exists(repo, &parent_rev, None, deadline)? {
        for pair in collect_diff_tree_blobs(repo, &parent_rev, commit_oid, None, deadline)? {
            seen.insert(pair);
        }
    }

    let blobs: Vec<(String, String)> = seen.into_iter().collect();
    scan_git_blobs(repo, &blobs, None, budget, started)
}

/// Sizes and scans `(path, blob_oid)` pairs via `cat-file --batch-check` and
/// chunked `cat-file --batch`, enforcing `budget` strictly and failing closed
/// on any unreadable, oversized, over-budget, or timed-out blob.
fn scan_git_blobs(
    repo: &Path,
    blobs: &[(String, String)],
    quarantine: Option<&ObjectQuarantine>,
    budget: &SnapshotScanBudget,
    started: Instant,
) -> Result<SnapshotGateReport, String> {
    let mut tally = Tally::default();
    if blobs.is_empty() {
        note_scan_completed();
        return Ok(SnapshotGateReport {
            tally,
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        });
    }

    let deadline = started + budget.time_budget;
    let mut check_stdin = Vec::with_capacity(blobs.len() * 41);
    for (_, oid) in blobs {
        check_stdin.extend_from_slice(oid.as_bytes());
        check_stdin.push(b'\n');
    }
    let checked = run_git_maybe_quarantined(
        repo,
        &["cat-file", "--batch-check"],
        Some(&check_stdin),
        quarantine,
        deadline,
    )?;
    if !checked.success {
        return Err("git cat-file --batch-check failed while sizing snapshot blobs".into());
    }
    let lines: Vec<&[u8]> = checked
        .stdout
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() != blobs.len() {
        return Err("git cat-file --batch-check returned an unexpected number of rows".into());
    }

    let mut admitted: Vec<(&str, &str, u64)> = Vec::new();
    let mut total_bytes: u64 = 0;
    for ((path, oid), line) in blobs.iter().zip(lines) {
        if started.elapsed() > budget.time_budget {
            tally.skip(path, SkipReason::TimeLimit, None);
            continue;
        }
        let Ok(text) = std::str::from_utf8(line) else {
            tally.skip(path, SkipReason::Unreadable, None);
            continue;
        };
        let mut parts = text.split_whitespace();
        let _got_oid = parts.next();
        let kind = parts.next();
        let size_str = parts.next();
        if kind != Some("blob") {
            tally.skip(path, SkipReason::Unreadable, None);
            continue;
        }
        let Ok(size) = size_str.unwrap_or("").parse::<u64>() else {
            tally.skip(path, SkipReason::Unreadable, None);
            continue;
        };
        if size > budget.max_file_bytes {
            tally.skip(path, SkipReason::Oversized, Some(size));
            continue;
        }
        if total_bytes.saturating_add(size) > budget.max_total_bytes {
            tally.skip(path, SkipReason::BudgetExhausted, Some(size));
            continue;
        }
        total_bytes = total_bytes.saturating_add(size);
        admitted.push((path.as_str(), oid.as_str(), size));
    }

    // Read admitted blobs in chunks bounded by CAT_FILE_BATCH_CHUNK_BYTES.
    let mut idx = 0;
    while idx < admitted.len() {
        if started.elapsed() > budget.time_budget {
            for &(path, _, size) in &admitted[idx..] {
                tally.skip(path, SkipReason::TimeLimit, Some(size));
            }
            break;
        }
        let mut chunk_bytes: u64 = 0;
        let start_idx = idx;
        let mut batch_stdin = Vec::new();
        while idx < admitted.len() {
            let (_, oid, size) = admitted[idx];
            if idx > start_idx && chunk_bytes.saturating_add(size) > CAT_FILE_BATCH_CHUNK_BYTES {
                break;
            }
            batch_stdin.extend_from_slice(oid.as_bytes());
            batch_stdin.push(b'\n');
            chunk_bytes = chunk_bytes.saturating_add(size);
            idx += 1;
        }
        let chunk = &admitted[start_idx..idx];
        let batch_run = run_git_maybe_quarantined(
            repo,
            &["cat-file", "--batch"],
            Some(&batch_stdin),
            quarantine,
            deadline,
        )?;
        if !batch_run.success {
            return Err("git cat-file --batch failed while reading snapshot blobs".into());
        }
        let mut cursor: usize = 0;
        let out = &batch_run.stdout;
        for &(path, _, expected_size) in chunk {
            let Some(nl_rel) = out[cursor..].iter().position(|b| *b == b'\n') else {
                tally.skip(path, SkipReason::Unreadable, Some(expected_size));
                continue;
            };
            let header = std::str::from_utf8(&out[cursor..cursor + nl_rel]).unwrap_or("");
            cursor += nl_rel + 1;
            let mut parts = header.split_whitespace();
            let _oid = parts.next();
            let kind = parts.next();
            let size_ok = parts
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|&s| kind == Some("blob") && s as u64 == expected_size);
            let Some(size) = size_ok else {
                tally.skip(path, SkipReason::Unreadable, Some(expected_size));
                continue;
            };
            if cursor.saturating_add(size) > out.len() {
                tally.skip(path, SkipReason::Unreadable, Some(expected_size));
                break;
            }
            let blob_bytes = &out[cursor..cursor + size];
            cursor += size;
            if cursor < out.len() && out[cursor] == b'\n' {
                cursor += 1;
            }
            tally.scan_blob(path, blob_bytes);
        }
    }

    note_scan_completed();
    Ok(SnapshotGateReport {
        tally,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_github_token() -> String {
        format!("{}{}", "ghp_", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8")
    }

    #[test]
    fn memory_scan_flags_secret_without_leaking_value_in_refusal() {
        let token = synthetic_github_token();
        let body = format!("export TOKEN={token}\n");
        let report = scan_memory_files(
            &[("config/app.env.rs", body.as_bytes())],
            &SnapshotScanBudget::default(),
        );
        assert!(!report.is_clean());
        assert_eq!(report.tally.hits_total, 1);
        let msg = report.format_refusal("test snapshot");
        assert!(msg.contains("config/app.env.rs:1"));
        assert!(!msg.contains(&token), "refusal must never echo secret");
    }

    #[test]
    fn memory_scan_fails_closed_on_oversized_and_budget_exhausted() {
        let budget = SnapshotScanBudget {
            max_file_bytes: 16,
            max_total_bytes: 20,
            time_budget: Duration::from_secs(5),
        };
        let report = scan_memory_files(
            &[
                ("big.txt", &[b'a'; 17]),
                ("first.txt", &[b'b'; 12]),
                ("second.txt", &[b'c'; 12]),
            ],
            &budget,
        );
        assert!(!report.is_clean());
        assert_eq!(report.tally.skipped_total, 2);
        assert_eq!(report.tally.skipped[0].reason, SkipReason::Oversized);
        assert_eq!(report.tally.skipped[1].reason, SkipReason::BudgetExhausted);
    }

    #[test]
    fn memory_scan_fails_closed_on_zero_time_budget() {
        let budget = SnapshotScanBudget {
            max_file_bytes: 1024,
            max_total_bytes: 1024,
            time_budget: Duration::ZERO,
        };
        let report = scan_memory_files(&[("a.txt", b"hello\n")], &budget);
        assert!(!report.is_clean());
        assert_eq!(report.tally.skipped_total, 1);
        assert_eq!(report.tally.skipped[0].reason, SkipReason::TimeLimit);
    }
}
