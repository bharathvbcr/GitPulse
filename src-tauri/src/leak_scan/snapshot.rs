//! Bounded in-process secret scanning for hidden snapshot creation and restore.
//!
//! Built on [`Tally`], [`BlobLines`], and [`dc_redact::find_secret`] with strict
//! per-file, total-byte, and wall-clock caps so pre-op hooks and restore gates
//! stay responsive and fail closed on any finding, limit, or read error.
//!
//! No matched credential text or file content is ever included in error strings
//! or summary reasons.

use super::{
    note_scan_completed, pair_sections, parse_patch, parse_raw, BlobLines, Paired, SkipReason,
    Tally,
};
use crate::engine::git_cli::{git, git_captured, git_with_stdin};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

/// Empty tree OIDs for SHA-1 and SHA-256 repositories (used when `HEAD` is unborn).
const EMPTY_TREE_SHA1: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
const EMPTY_TREE_SHA256: &str = "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321";

/// Diff options matching [`super::staged`]: no external diff driver, no
/// textconv filter, no colour codes, no nested submodule diffs, consistent
/// rename detection.
const DIFF_OPTIONS: [&str; 5] = [
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--submodule=short",
    "-M",
];

/// Chunk size for streaming reads from disk into [`BlobLines`].
const READ_CHUNK: usize = 256 * 1024;

/// Strict per-file, total-byte, and wall-clock limits for snapshot scans.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotScanLimits {
    /// Maximum size of any single file or blob scanned. Larger inputs are skipped.
    pub file_bytes: u64,
    /// Maximum total bytes read across all inputs in one scan.
    pub total_bytes: u64,
    /// Wall-clock deadline for the scan. Remaining inputs past this are skipped.
    pub time: Duration,
}

impl SnapshotScanLimits {
    /// Fast, strict caps for pre-op hook snapshots (`record_op_snapshot`).
    pub const PRE_OP: Self = Self {
        file_bytes: 8 * 1024 * 1024,
        total_bytes: 32 * 1024 * 1024,
        time: Duration::from_secs(5),
    };

    /// Caps for turn checkpoint tracked/staged pre-write scans.
    pub const TURN_CHECKPOINT: Self = Self {
        file_bytes: 8 * 1024 * 1024,
        total_bytes: 32 * 1024 * 1024,
        time: Duration::from_secs(20),
    };

    /// Caps for handoff snapshot vetting (`vet_snapshot_files`).
    pub const HANDOFF: Self = Self {
        file_bytes: 8 * 1024 * 1024,
        total_bytes: 32 * 1024 * 1024,
        time: Duration::from_secs(15),
    };

    /// Caps for land proposal file scanning (`create_proposal`).
    pub const PROPOSAL: Self = Self {
        file_bytes: 8 * 1024 * 1024,
        total_bytes: 32 * 1024 * 1024,
        time: Duration::from_secs(15),
    };

    /// Caps for pre-restore diff scans (`undo_op_snapshot`, `restore_turn_checkpoint`).
    pub const RESTORE: Self = Self {
        file_bytes: 8 * 1024 * 1024,
        total_bytes: 32 * 1024 * 1024,
        time: Duration::from_secs(15),
    };
}

/// Whether `rel` stays strictly inside the repository root.
fn is_inside(rel: &str) -> bool {
    !rel.is_empty()
        && Path::new(rel)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// Opens a regular file non-blocking without following symlinks and streams at
/// most `cap` bytes into `tally` via [`BlobLines`].
fn stream_regular_file(
    full: &Path,
    rel: &str,
    cap: u64,
    tally: &mut Tally,
) -> (u64, Option<SkipReason>) {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = match options.open(full) {
        Ok(file) => file,
        Err(_) => return (0, Some(SkipReason::Unreadable)),
    };
    match file.metadata() {
        Ok(meta) if meta.is_file() => {}
        _ => return (0, Some(SkipReason::Unreadable)),
    }

    let mut reader = file.take(cap.saturating_add(1));
    let mut lines = BlobLines::new(tally, rel);
    let mut buf = vec![0u8; READ_CHUNK];
    let mut bytes = 0u64;
    let mut skipped = None;
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                bytes += n as u64;
                if bytes > cap {
                    skipped = Some(SkipReason::Oversized);
                    break;
                }
                lines.feed(&buf[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => {
                skipped = Some(SkipReason::Unreadable);
                break;
            }
        }
    }
    lines.finish();
    (bytes, skipped)
}

/// Reads a regular file up to `cap` bytes without blocking on special files
/// and scans it with [`Tally::scan_blob`].
fn read_and_scan_blob_file(
    full: &Path,
    rel: &str,
    cap: u64,
    tally: &mut Tally,
) -> (u64, Option<SkipReason>) {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = match options.open(full) {
        Ok(file) => file,
        Err(_) => return (0, Some(SkipReason::Unreadable)),
    };
    match file.metadata() {
        Ok(meta) if meta.is_file() => {}
        _ => return (0, Some(SkipReason::Unreadable)),
    }
    let mut bytes = Vec::new();
    if file
        .take(cap.saturating_add(1))
        .read_to_end(&mut bytes)
        .is_err()
    {
        return (bytes.len() as u64, Some(SkipReason::Unreadable));
    }
    let read_len = bytes.len() as u64;
    if read_len > cap {
        return (read_len, Some(SkipReason::Oversized));
    }
    tally.scan_blob(rel, &bytes);
    (read_len, None)
}

/// Scans an explicit list of repo-relative paths on disk using [`Tally::scan_blob`]
/// under `limits`. Deleted paths (`NotFound`) and submodule directories are ignored;
/// any oversized, over-budget, timed-out, special, or unreadable path records a
/// typed [`SkipReason`] on the returned [`Tally`].
pub fn scan_paths_on_disk(repo: &Path, paths: &[String], limits: SnapshotScanLimits) -> Tally {
    let started = Instant::now();
    let deadline = started + limits.time;
    let mut tally = Tally::default();
    let mut budget_left = limits.total_bytes;

    for (idx, rel) in paths.iter().enumerate() {
        if Instant::now() >= deadline {
            tally.skip_many(rel, SkipReason::TimeLimit, None, (paths.len() - idx) as u64);
            break;
        }
        if !is_inside(rel) {
            tally.skip(rel, SkipReason::Unreadable, None);
            continue;
        }
        let full = repo.join(rel);
        let meta = match std::fs::symlink_metadata(&full) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                tally.skip(rel, SkipReason::Unreadable, None);
                continue;
            }
        };
        if meta.is_dir() {
            continue;
        }
        if meta.file_type().is_symlink() {
            match std::fs::read_link(&full) {
                Ok(target) => {
                    let target_bytes = target.to_string_lossy().into_owned().into_bytes();
                    let len = target_bytes.len() as u64;
                    if len > limits.file_bytes {
                        tally.skip(rel, SkipReason::Oversized, Some(len));
                    } else if len > budget_left {
                        tally.skip(rel, SkipReason::BudgetExhausted, Some(len));
                    } else {
                        budget_left -= len;
                        tally.scan_blob(rel, &target_bytes);
                    }
                }
                Err(_) => tally.skip(rel, SkipReason::Unreadable, None),
            }
            continue;
        }
        if !meta.is_file() {
            tally.skip(rel, SkipReason::Unreadable, None);
            continue;
        }
        let size = meta.len();
        if size > limits.file_bytes {
            tally.skip(rel, SkipReason::Oversized, Some(size));
        } else if size > budget_left {
            tally.skip(rel, SkipReason::BudgetExhausted, Some(size));
        } else {
            let (read_bytes, skipped) =
                read_and_scan_blob_file(&full, rel, limits.file_bytes, &mut tally);
            budget_left = budget_left.saturating_sub(read_bytes);
            if let Some(reason) = skipped {
                tally.skip(rel, reason, Some(read_bytes));
            }
        }
    }

    note_scan_completed();
    tally
}

/// Scans a set of Git blob objects identified by `(path, oid)` via `cat-file`,
/// enforcing the remaining byte budget, per-file cap, and wall-clock deadline.
fn scan_git_blobs_bounded(
    repo: &Path,
    blobs: &[(&str, &str)],
    file_bytes: u64,
    budget_left: &mut u64,
    deadline: Instant,
    tally: &mut Tally,
) -> Result<(), String> {
    if blobs.is_empty() {
        return Ok(());
    }
    if Instant::now() >= deadline {
        tally.skip_many(blobs[0].0, SkipReason::TimeLimit, None, blobs.len() as u64);
        return Ok(());
    }

    let mut check_req = Vec::new();
    for &(_, oid) in blobs {
        check_req.extend_from_slice(oid.as_bytes());
        check_req.push(b'\n');
    }
    let checked = git_with_stdin(repo, &["cat-file", "--batch-check"], &check_req)
        .map_err(|_| "git could not size staged or snapshot blobs".to_string())?;
    let lines: Vec<&[u8]> = checked
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() != blobs.len() {
        return Err("git sized a different number of blobs than requested".to_string());
    }

    let mut wanted: Vec<(&str, &str)> = Vec::new();
    for (idx, (&(path, dst_oid), line)) in blobs.iter().zip(lines).enumerate() {
        if Instant::now() >= deadline {
            tally.skip_many(
                path,
                SkipReason::TimeLimit,
                None,
                (blobs.len() - idx) as u64,
            );
            break;
        }
        let text = String::from_utf8_lossy(line);
        let mut parts = text.split(' ');
        let (Some(oid), Some(kind), Some(size_str)) = (parts.next(), parts.next(), parts.next())
        else {
            tally.skip(path, SkipReason::Unreadable, None);
            continue;
        };
        let size: Option<u64> = size_str.parse().ok();
        match (oid == dst_oid, kind, size) {
            (true, "blob", Some(size)) if size > file_bytes => {
                tally.skip(path, SkipReason::Oversized, Some(size));
            }
            (true, "blob", Some(size)) if size > *budget_left => {
                tally.skip(path, SkipReason::BudgetExhausted, Some(size));
            }
            (true, "blob", Some(size)) => {
                *budget_left -= size;
                wanted.push((path, dst_oid));
            }
            _ => tally.skip(path, SkipReason::Unreadable, size),
        }
    }

    if wanted.is_empty() {
        return Ok(());
    }
    if Instant::now() >= deadline {
        tally.skip_many(
            wanted[0].0,
            SkipReason::TimeLimit,
            None,
            wanted.len() as u64,
        );
        return Ok(());
    }

    let mut batch_req = Vec::new();
    for &(_, oid) in &wanted {
        batch_req.extend_from_slice(oid.as_bytes());
        batch_req.push(b'\n');
    }
    let out = git_with_stdin(repo, &["cat-file", "--batch"], &batch_req)
        .map_err(|_| "git could not read staged or snapshot blobs".to_string())?;
    let mut at = 0usize;
    for (idx, (path, dst_oid)) in wanted.iter().enumerate() {
        if Instant::now() >= deadline {
            tally.skip_many(
                path,
                SkipReason::TimeLimit,
                None,
                (wanted.len() - idx) as u64,
            );
            break;
        }
        let Some(header_end) = out[at..].iter().position(|b| *b == b'\n').map(|n| at + n) else {
            return Err("git returned fewer blobs than requested".to_string());
        };
        let header = String::from_utf8_lossy(&out[at..header_end]);
        let size: Option<usize> = header.rsplit(' ').next().and_then(|s| s.parse().ok());
        let body_start = header_end + 1;
        match size {
            Some(size) if header.starts_with(dst_oid) && body_start + size <= out.len() => {
                tally.scan_blob(path, &out[body_start..body_start + size]);
                at = body_start + size + 1;
            }
            _ => {
                return Err("git returned a blob in an unexpected form".to_string());
            }
        }
    }
    Ok(())
}

/// Scans all modified tracked files on disk (vs `HEAD`) and all staged index
/// blobs (vs `HEAD`) under strict file-size, total-byte, and wall-clock limits.
///
/// Requires `HEAD` to exist (callers with unborn `HEAD` have no tracked changes
/// to stash or checkpoint). Fails closed on git errors, findings, or skips.
pub fn scan_tracked_and_staged(repo: &Path, limits: SnapshotScanLimits) -> Result<Tally, String> {
    let started = Instant::now();
    let deadline = started + limits.time;
    let mut tally = Tally::default();
    let mut budget_left = limits.total_bytes;

    // 1. Modified tracked files (and newly staged files) in the working tree.
    let worktree_raw = git(repo, &["diff", "--name-only", "-z", "HEAD"])
        .map_err(|_| "git could not list modified tracked files".to_string())?;
    let paths: Vec<String> = worktree_raw
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    for (idx, rel) in paths.iter().enumerate() {
        if Instant::now() >= deadline {
            tally.skip_many(rel, SkipReason::TimeLimit, None, (paths.len() - idx) as u64);
            note_scan_completed();
            return Ok(tally);
        }
        if !is_inside(rel) {
            tally.skip(rel, SkipReason::Unreadable, None);
            continue;
        }
        let full = repo.join(rel);
        let meta = match std::fs::symlink_metadata(&full) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                tally.skip(rel, SkipReason::Unreadable, None);
                continue;
            }
        };
        if meta.is_dir() {
            continue;
        }
        if meta.file_type().is_symlink() {
            match std::fs::read_link(&full) {
                Ok(target) => {
                    let target_bytes = target.to_string_lossy().into_owned().into_bytes();
                    let len = target_bytes.len() as u64;
                    if len > limits.file_bytes {
                        tally.skip(rel, SkipReason::Oversized, Some(len));
                    } else if len > budget_left {
                        tally.skip(rel, SkipReason::BudgetExhausted, Some(len));
                    } else {
                        budget_left -= len;
                        tally.scan_blob(rel, &target_bytes);
                    }
                }
                Err(_) => tally.skip(rel, SkipReason::Unreadable, None),
            }
            continue;
        }
        if !meta.is_file() {
            tally.skip(rel, SkipReason::Unreadable, None);
            continue;
        }
        let size = meta.len();
        if size > limits.file_bytes {
            tally.skip(rel, SkipReason::Oversized, Some(size));
        } else if size > budget_left {
            tally.skip(rel, SkipReason::BudgetExhausted, Some(size));
        } else {
            let (read_bytes, skipped) =
                stream_regular_file(&full, rel, limits.file_bytes, &mut tally);
            budget_left = budget_left.saturating_sub(read_bytes);
            if let Some(reason) = skipped {
                tally.skip(rel, reason, Some(read_bytes));
            }
        }
    }

    // 2. Staged index blobs (catches secrets staged in the index even if
    //    reverted or removed in the working tree).
    let staged_raw = git(
        repo,
        &[
            "diff",
            "--cached",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--submodule=short",
            "-M",
            "--raw",
            "-z",
            "--no-abbrev",
            "HEAD",
        ],
    )
    .map_err(|_| "git could not list staged changes".to_string())?;
    let staged_entries = parse_raw(&staged_raw)
        .ok_or_else(|| "staged-change listing was not in the expected form".to_string())?;
    let staged_blobs: Vec<(&str, &str)> = staged_entries
        .iter()
        .filter(|e| e.has_blob())
        .map(|e| (e.path.as_str(), e.dst_oid.as_str()))
        .collect();
    scan_git_blobs_bounded(
        repo,
        &staged_blobs,
        limits.file_bytes,
        &mut budget_left,
        deadline,
        &mut tally,
    )?;

    note_scan_completed();
    Ok(tally)
}

/// Scans the diff from `base_rev` to `target_rev` (added text lines + changed
/// binary blobs) under `limits`.
pub fn scan_diff_against_base(
    repo: &Path,
    base_rev: &str,
    target_rev: &str,
    limits: SnapshotScanLimits,
) -> Result<Tally, String> {
    let started = Instant::now();
    let deadline = started + limits.time;
    let mut tally = Tally::default();
    let mut budget_left = limits.total_bytes;

    let mut raw_args = vec!["diff"];
    raw_args.extend_from_slice(&DIFF_OPTIONS);
    raw_args.extend_from_slice(&["--raw", "-z", "--no-abbrev", base_rev, target_rev]);
    let raw =
        git(repo, &raw_args).map_err(|_| "git could not list snapshot diff entries".to_string())?;
    let entries = parse_raw(&raw)
        .ok_or_else(|| "snapshot diff listing was not in the expected form".to_string())?;
    if entries.is_empty() {
        note_scan_completed();
        return Ok(tally);
    }

    let mut patch_args = vec!["diff"];
    patch_args.extend_from_slice(&DIFF_OPTIONS);
    patch_args.extend_from_slice(&["-p", "-U0", base_rev, target_rev]);
    let patch =
        git(repo, &patch_args).map_err(|_| "git could not produce snapshot diff".to_string())?;
    if patch.len() as u64 > limits.total_bytes {
        tally.skip_many(
            &entries[0].path,
            SkipReason::BudgetExhausted,
            Some(patch.len() as u64),
            entries.len() as u64,
        );
        note_scan_completed();
        return Ok(tally);
    }

    let sections = parse_patch(&patch).map_err(|e| e.describe().to_string())?;
    let pairs = pair_sections(&sections, &entries).map_err(|m| m.describe())?;

    let mut binary_blobs: Vec<(&str, &str)> = Vec::new();
    for (
        idx,
        Paired {
            section,
            entry,
            removed_half,
        },
    ) in pairs.iter().enumerate()
    {
        if Instant::now() >= deadline {
            tally.skip_many(
                &entry.path,
                SkipReason::TimeLimit,
                None,
                (pairs.len() - idx) as u64,
            );
            note_scan_completed();
            return Ok(tally);
        }
        if section.binary {
            if !removed_half && entry.has_blob() {
                binary_blobs.push((entry.path.as_str(), entry.dst_oid.as_str()));
            }
            continue;
        }
        if section.added.is_empty() {
            continue;
        }
        let section_bytes: u64 = section
            .added
            .iter()
            .map(|(_, range)| (range.end - range.start) as u64)
            .sum();
        if section_bytes > limits.file_bytes {
            tally.skip(&entry.path, SkipReason::Oversized, Some(section_bytes));
            continue;
        }
        if section_bytes > budget_left {
            tally.skip(
                &entry.path,
                SkipReason::BudgetExhausted,
                Some(section_bytes),
            );
            continue;
        }
        budget_left -= section_bytes;
        tally.inputs_scanned += 1;
        for (line_no, range) in &section.added {
            tally.scan_line(&entry.path, *line_no, &patch[range.clone()]);
        }
    }

    if !binary_blobs.is_empty() {
        scan_git_blobs_bounded(
            repo,
            &binary_blobs,
            limits.file_bytes,
            &mut budget_left,
            deadline,
            &mut tally,
        )?;
    }

    note_scan_completed();
    Ok(tally)
}

/// Resolves `HEAD` (falling back to the empty tree when `HEAD` is unborn) and
/// scans the diff from `HEAD` to `target_rev` under `limits`.
pub fn scan_diff_against_head(
    repo: &Path,
    target_rev: &str,
    limits: SnapshotScanLimits,
) -> Result<Tally, String> {
    let head = git_captured(repo, &["rev-parse", "--verify", "-q", "HEAD"])
        .map_err(|_| "git could not resolve HEAD for snapshot scan".to_string())?;
    let base = if head.success {
        "HEAD"
    } else {
        let target_len = target_rev.trim().len();
        if target_len == 64 {
            EMPTY_TREE_SHA256
        } else {
            EMPTY_TREE_SHA1
        }
    };
    scan_diff_against_base(repo, base, target_rev, limits)
}

/// Formats a sanitized, secret-free summary explaining why a [`Tally`] was not
/// clean. Never includes matched secret text or line contents.
pub fn format_tally_reason(tally: &Tally) -> String {
    let mut parts = Vec::new();
    if tally.hits_total > 0 {
        let mut sample: Vec<String> = tally
            .hits
            .iter()
            .take(3)
            .map(|h| format!("{} ({}:{})", h.rule, h.path, h.line))
            .collect();
        if tally.hits_total as usize > sample.len() {
            sample.push(format!(
                "+{} more",
                tally.hits_total as usize - sample.len()
            ));
        }
        parts.push(format!(
            "detected {} potential secret(s): {}",
            tally.hits_total,
            sample.join(", ")
        ));
    }
    if tally.skipped_total > 0 {
        let mut sample: Vec<String> = tally
            .skipped
            .iter()
            .take(3)
            .map(|s| format!("{} ({})", s.path, s.reason.describe()))
            .collect();
        if tally.skipped_total as usize > sample.len() {
            sample.push(format!(
                "+{} more",
                tally.skipped_total as usize - sample.len()
            ));
        }
        parts.push(format!(
            "{} input(s) could not be scanned within limits: {}",
            tally.skipped_total,
            sample.join(", ")
        ));
    }
    if parts.is_empty() {
        "secret scan did not complete cleanly".to_string()
    } else {
        parts.join("; ")
    }
}
