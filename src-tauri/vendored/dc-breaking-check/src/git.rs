//! Bounded local-only git inspection helpers for commit ranges.
//!
//! All git invocations run through `dc_proc` with wall-clock deadlines,
//! output caps, `GIT_TERMINAL_PROMPT=0`, and `--no-optional-locks`.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Result};
use dc_proc::{git_with_program, run_bounded, Bounds};

const GIT_DEADLINE: Duration = Duration::from_secs(30);
const MAX_DIFF_STDOUT: usize = 32 * 1024 * 1024;
const MAX_BLOB_STDOUT: usize = 4 * 1024 * 1024;
const MAX_STDERR: usize = 64 * 1024;

/// A single changed file in `base..head`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: String,
    pub status: FileStatus,
    pub old_path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
}

impl FileStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
            Self::Renamed => "renamed",
        }
    }
}

/// Changed line ranges `(start_line, end_line)` (1-indexed, inclusive) per file
/// in the post-image of `base..head`.
pub type ChangedLineMap = BTreeMap<String, Vec<(u32, u32)>>;

fn run_git_bytes(root: &Path, args: &[&str], stdout_cap: usize) -> Result<Vec<u8>> {
    let mut cmd = git_with_program(OsStr::new("git"), root, args)
        .map_err(|e| anyhow::anyhow!("git setup failed: {e}"))?;
    let captured = run_bounded(
        &mut cmd,
        Bounds {
            deadline: GIT_DEADLINE,
            stdout_cap,
            stderr_cap: MAX_STDERR,
        },
    )
    .map_err(|e| anyhow::anyhow!("git {:?} failed: {e}", args.first().unwrap_or(&"")))?;
    if !captured.status.success() {
        bail!(
            "git {} exited {}: {}",
            args.join(" "),
            captured.status,
            captured.stderr_trimmed()
        );
    }
    if captured.stdout_truncated {
        bail!(
            "git {} output exceeded cap ({} bytes)",
            args.join(" "),
            stdout_cap
        );
    }
    Ok(captured.stdout)
}

/// Canonicalize a revision to its 40-char (or SHA-256 64-char) commit OID.
pub fn resolve_commit_oid(root: &Path, rev: &str) -> Result<String> {
    let spec = format!("{rev}^{{commit}}");
    let raw = run_git_bytes(root, &["rev-parse", "--verify", &spec], 4096)?;
    let oid = String::from_utf8_lossy(&raw).trim().to_string();
    if !(7..=64).contains(&oid.len()) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("invalid commit OID for {rev:?}: {oid:?}");
    }
    Ok(oid)
}

/// List changed files between `base_sha` and `head_sha` using NUL-delimited
/// `--name-status -z`.
pub fn diff_changed_files(root: &Path, base_sha: &str, head_sha: &str) -> Result<Vec<ChangedFile>> {
    let raw = run_git_bytes(
        root,
        &["diff", "--name-status", "-z", "-M", base_sha, head_sha],
        MAX_DIFF_STDOUT,
    )?;
    let mut tokens = raw.split(|&b| b == 0).filter(|t| !t.is_empty());
    let mut out = Vec::new();
    while let Some(status_bytes) = tokens.next() {
        let status_str = String::from_utf8_lossy(status_bytes);
        let code = status_str.as_bytes().first().copied().unwrap_or(b'?');
        match code {
            b'R' | b'C' => {
                let Some(old_b) = tokens.next() else { break };
                let Some(new_b) = tokens.next() else { break };
                let old_path = normalize_path(&String::from_utf8_lossy(old_b));
                let new_path = normalize_path(&String::from_utf8_lossy(new_b));
                out.push(ChangedFile {
                    path: new_path,
                    status: if code == b'R' {
                        FileStatus::Renamed
                    } else {
                        FileStatus::Added
                    },
                    old_path: Some(old_path),
                });
            }
            b'A' => {
                let Some(p_b) = tokens.next() else { break };
                out.push(ChangedFile {
                    path: normalize_path(&String::from_utf8_lossy(p_b)),
                    status: FileStatus::Added,
                    old_path: None,
                });
            }
            b'D' => {
                let Some(p_b) = tokens.next() else { break };
                out.push(ChangedFile {
                    path: normalize_path(&String::from_utf8_lossy(p_b)),
                    status: FileStatus::Deleted,
                    old_path: None,
                });
            }
            b'M' | b'T' => {
                let Some(p_b) = tokens.next() else { break };
                out.push(ChangedFile {
                    path: normalize_path(&String::from_utf8_lossy(p_b)),
                    status: FileStatus::Modified,
                    old_path: None,
                });
            }
            _ => {
                // Skip unknown status token's path if present.
                let _ = tokens.next();
            }
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// Read UTF-8 blob text at `rev:path`. Returns `Ok(None)` when the path does
/// not exist at `rev` or is non-UTF-8/binary.
pub fn show_file_at_rev(root: &Path, rev: &str, path: &str) -> Result<Option<String>> {
    let spec = format!("{rev}:{path}");
    let mut cmd = git_with_program(OsStr::new("git"), root, ["show", &spec])
        .map_err(|e| anyhow::anyhow!("git show setup failed: {e}"))?;
    let captured = run_bounded(
        &mut cmd,
        Bounds {
            deadline: GIT_DEADLINE,
            stdout_cap: MAX_BLOB_STDOUT,
            stderr_cap: MAX_STDERR,
        },
    )
    .map_err(|e| anyhow::anyhow!("git show {spec} failed: {e}"))?;
    if !captured.status.success() {
        return Ok(None);
    }
    if captured.stdout_truncated {
        bail!("blob {spec} exceeds size cap ({MAX_BLOB_STDOUT} bytes)");
    }
    if captured.stdout.contains(&0) {
        return Ok(None);
    }
    match String::from_utf8(captured.stdout) {
        Ok(text) => Ok(Some(text)),
        Err(_) => Ok(None),
    }
}

/// Parse post-image changed line ranges per file from `git diff -U0`.
pub fn diff_changed_lines(root: &Path, base_sha: &str, head_sha: &str) -> Result<ChangedLineMap> {
    let raw = run_git_bytes(
        root,
        &[
            "diff",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            base_sha,
            head_sha,
        ],
        MAX_DIFF_STDOUT,
    )?;
    let text = String::from_utf8_lossy(&raw);
    let mut map: ChangedLineMap = BTreeMap::new();
    let mut current_file: Option<String> = None;

    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("+++ b/") {
            current_file = Some(normalize_path(rest));
            continue;
        }
        if line.starts_with("+++ /dev/null") {
            current_file = None;
            continue;
        }
        if line.starts_with("@@ ") {
            if let Some(ref file) = current_file {
                if let Some((start, end)) = parse_hunk_new_range(line) {
                    map.entry(file.clone()).or_default().push((start, end));
                }
            }
        }
    }
    Ok(map)
}

fn parse_hunk_new_range(header: &str) -> Option<(u32, u32)> {
    // Format: @@ -a,b +c,d @@ ...
    let plus_pos = header.find('+')?;
    let after_plus = &header[plus_pos + 1..];
    let end_pos = after_plus.find([' ', '@']).unwrap_or(after_plus.len());
    let spec = &after_plus[..end_pos];
    if let Some((s, c)) = spec.split_once(',') {
        let start: u32 = s.parse().ok()?;
        let count: u32 = c.parse().ok()?;
        if count == 0 {
            // Pure deletion at `start`: mark the anchor line.
            Some((start.max(1), start.max(1)))
        } else {
            Some((start.max(1), start.saturating_add(count).saturating_sub(1)))
        }
    } else {
        let start: u32 = spec.parse().ok()?;
        Some((start.max(1), start.max(1)))
    }
}

pub fn normalize_path(path: &str) -> String {
    let cleaned = path.replace('\\', "/");
    cleaned.trim_start_matches("./").to_string()
}

/// Set of all normalized changed file paths (including renamed targets).
pub fn changed_file_set(files: &[ChangedFile]) -> BTreeSet<String> {
    files.iter().map(|f| f.path.clone()).collect()
}
