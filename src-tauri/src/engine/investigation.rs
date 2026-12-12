//! Forensic Git investigation engine: filtered blame options, rename-following
//! file history (`--follow`), line-range evolution (`-L`), and pickaxe /
//! diff-regex search (`-S` / `-G`).
//!
//! Every Git invocation runs through `git_cli::git_observed` with a strict
//! timeout, output byte cap, and cooperative cancellation observer so long
//! pickaxe or line-history walks terminate cleanly and report partial or
//! cancelled state instead of hanging or exhausting memory.

use crate::engine::git_cli::{self, sandbox_join, sandbox_join_canonical, validate_repo_git_safe};
use crate::engine::process::{Incomplete, OutputStream, ProcessObserver};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

/// Default and ceiling commit counts for paginated investigation queries.
pub const DEFAULT_MAX_COMMITS: usize = 50;
pub const MAX_COMMITS_CEILING: usize = 500;
/// Maximum stdout bytes read from a single investigation `git log` process.
pub const MAX_INVESTIGATION_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
/// Maximum pattern length accepted for `-S` / `-G` pickaxe queries.
pub const MAX_PATTERN_BYTES: usize = 1024;
/// Maximum characters retained for a single `-L` commit patch hunk.
pub const MAX_PATCH_CHARS: usize = 16_000;
/// Below the shared cancel registry's 30 s auto-trip so slow walks report
/// `deadline` rather than `cancelled`.
pub(crate) const INVESTIGATION_TIMEOUT: Duration = Duration::from_secs(25);

const RECORD_SEP: char = '\x1e';
const FIELD_SEP: char = '\x1f';

fn default_true() -> bool {
    true
}

/// Shared blame noise-filter and movement-detection flags used by
/// `cmd_get_file_blame`, `GitReader::get_file_blame`, `blame_at_revision`,
/// and the Investigation workbench.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BlameOptions {
    /// Ignore whitespace changes (`-w`).
    #[serde(default)]
    pub ignore_whitespace: bool,
    /// Detect lines moved or copied within the same file (`-M`).
    #[serde(default)]
    pub detect_moved: bool,
    /// Detect lines moved or copied from other files (`-C -C`).
    #[serde(default)]
    pub detect_copied: bool,
    /// Repository-relative path to a git blame ignore-revs file
    /// (`--ignore-revs-file=<path>`). Validated via `sandbox_join` and
    /// `sandbox_join_canonical`.
    #[serde(default)]
    pub ignore_revs_file: Option<String>,
}

/// Builds the `git blame` argv after `git` for both working-tree and
/// revision-pinned blame calls, validating `file_path` and any
/// `--ignore-revs-file` target against repository containment.
pub fn build_blame_args(
    repo: &Path,
    file_path: &str,
    revision_oid: Option<&str>,
    options: Option<&BlameOptions>,
) -> Result<Vec<String>, CommandError> {
    sandbox_join(repo, file_path)?;
    let mut args = vec!["blame".to_string(), "--porcelain".to_string()];
    if let Some(opts) = options {
        if opts.ignore_whitespace {
            args.push("-w".to_string());
        }
        if opts.detect_moved {
            args.push("-M".to_string());
        }
        if opts.detect_copied {
            // Two `-C` flags also look for copies in files left unmodified by
            // the commit that created the file, not only files it modified.
            args.push("-C".to_string());
            args.push("-C".to_string());
        }
        if let Some(raw_revs) = opts.ignore_revs_file.as_deref() {
            let trimmed = raw_revs.trim();
            if !trimmed.is_empty() {
                // Lexical + canonical containment so a symlinked ignore-revs
                // file cannot read outside the repository root.
                sandbox_join(repo, trimmed)?;
                let resolved = sandbox_join_canonical(repo, trimmed)?;
                let meta = std::fs::metadata(&resolved).map_err(|e| {
                    format!("Blame unavailable: cannot read ignore-revs file '{trimmed}': {e}")
                })?;
                if !meta.is_file() {
                    return Err(format!(
                        "Blame unavailable: ignore-revs path '{trimmed}' is not a regular file"
                    )
                    .into());
                }
                args.push(format!("--ignore-revs-file={}", resolved.to_string_lossy()));
                // Porcelain emits `ignored` / `unblamable` only when these are
                // set, so the UI can mark lines attributed past an ignored rev.
                args.splice(
                    0..0,
                    [
                        "-c",
                        "blame.markIgnoredLines=true",
                        "-c",
                        "blame.markUnblamableLines=true",
                    ]
                    .map(String::from),
                );
            }
        }
    }
    if let Some(oid) = revision_oid {
        args.push(oid.to_string());
    }
    args.push("--".to_string());
    args.push(file_path.to_string());
    Ok(args)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileHistoryOptions {
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub max_commits: Option<usize>,
    #[serde(default)]
    pub skip: Option<usize>,
    #[serde(default = "default_true")]
    pub follow: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileHistoryEntry {
    pub id: String,
    pub short_id: String,
    pub author_name: String,
    pub author_email: String,
    pub timestamp: i64,
    pub summary: String,
    /// Path of the file at this commit (tracks renames when `--follow` is on).
    pub path: String,
    /// Previous path before a rename in this commit, if renamed here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_path: Option<String>,
    /// Git status code for the file in this commit (`A`, `M`, `D`, `R100`, …).
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileHistoryReport {
    pub entries: Vec<FileHistoryEntry>,
    pub has_more: bool,
    pub truncated: bool,
    pub truncated_reason: Option<String>,
    pub revision: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LineHistoryOptions {
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub max_commits: Option<usize>,
    #[serde(default)]
    pub skip: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LineHistoryEntry {
    pub id: String,
    pub short_id: String,
    pub author_name: String,
    pub author_email: String,
    pub timestamp: i64,
    pub summary: String,
    pub patch: String,
    pub patch_clipped: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LineHistoryReport {
    pub entries: Vec<LineHistoryEntry>,
    pub file_path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub has_more: bool,
    pub truncated: bool,
    pub truncated_reason: Option<String>,
    pub revision: String,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PickaxeMode {
    /// `-S`: commits that changed the number of occurrences of a string.
    #[default]
    String,
    /// `-G`: commits whose patch text contains added/removed lines matching a regex.
    Regex,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PickaxeOptions {
    #[serde(default)]
    pub mode: PickaxeMode,
    #[serde(default)]
    pub ignore_case: bool,
    #[serde(default)]
    pub file_path: Option<String>,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub max_commits: Option<usize>,
    #[serde(default)]
    pub skip: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PickaxeFileChange {
    pub status: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PickaxeHit {
    pub id: String,
    pub short_id: String,
    pub author_name: String,
    pub author_email: String,
    pub timestamp: i64,
    pub summary: String,
    pub files: Vec<PickaxeFileChange>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PickaxeReport {
    pub hits: Vec<PickaxeHit>,
    pub mode: PickaxeMode,
    pub pattern: String,
    pub has_more: bool,
    pub truncated: bool,
    pub truncated_reason: Option<String>,
    pub revision: String,
}

/// Polls the caller's cancel token as output streams from Git so long-running
/// pickaxe or `-L` walks terminate promptly on cancel.
struct CancelObserver<'a> {
    user_cancel: &'a dyn Fn() -> bool,
    user_cancelled: bool,
}

impl ProcessObserver for CancelObserver<'_> {
    fn cancelled(&self) -> bool {
        self.user_cancelled || (self.user_cancel)()
    }

    fn cancellation(&self) -> Option<CommandError> {
        if self.user_cancelled || (self.user_cancel)() {
            Some(crate::engine::process::read_cancel::cancelled())
        } else {
            None
        }
    }

    fn output(&mut self, _stream: OutputStream, _bytes: &[u8]) {
        if (self.user_cancel)() {
            self.user_cancelled = true;
        }
    }
}

fn clamp_max_commits(requested: Option<usize>) -> usize {
    requested
        .unwrap_or(DEFAULT_MAX_COMMITS)
        .clamp(1, MAX_COMMITS_CEILING)
}

fn literal_pathspec(path: &str) -> String {
    format!(":(literal){path}")
}

fn validate_pattern(pattern: &str) -> Result<(), CommandError> {
    if pattern.is_empty() {
        return Err("Enter a search pattern for pickaxe investigation".into());
    }
    if pattern.len() > MAX_PATTERN_BYTES {
        return Err(format!("The search pattern exceeds {MAX_PATTERN_BYTES} bytes").into());
    }
    if pattern.chars().any(|c| c == '\0' || c == '\n' || c == '\r') {
        return Err("The search pattern must be a single line".into());
    }
    Ok(())
}

fn peel_commit(repo: &Path, revision: Option<&str>) -> Result<String, CommandError> {
    let raw = revision
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("HEAD");
    crate::engine::git_writer::validate_oid_or_revision(raw)?;
    let spec = format!("{raw}^{{commit}}");
    let oid = git_cli::git_text(repo, &["rev-parse", "--verify", "--quiet", spec.as_str()])
        .map_err(|_| format!("'{raw}' does not name a commit"))?;
    let oid = oid.trim().to_string();
    if !matches!(oid.len(), 40 | 64) || !oid.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("'{raw}' does not name a commit").into());
    }
    Ok(oid)
}

fn incomplete_reason(incomplete: &Incomplete) -> String {
    match incomplete {
        Incomplete::Deadline { .. } => "deadline".to_string(),
        Incomplete::OverCap(_) | Incomplete::Unread(_) => "output_cap".to_string(),
    }
}

fn clip_patch(patch: &str) -> (String, bool) {
    if patch.chars().count() > MAX_PATCH_CHARS {
        (patch.chars().take(MAX_PATCH_CHARS).collect(), true)
    } else {
        (patch.to_string(), false)
    }
}

fn short_oid(oid: &str) -> String {
    oid.chars().take(7).collect()
}

fn parse_commit_header(header: &str) -> Option<(String, String, String, i64, String)> {
    let mut parts = header.splitn(5, FIELD_SEP);
    let id = parts.next()?.trim();
    if !(32..=64).contains(&id.len()) || !id.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let author_name = parts.next()?.to_string();
    let author_email = parts.next()?.to_string();
    let timestamp = parts.next()?.trim().parse::<i64>().unwrap_or(0);
    let summary = parts
        .next()
        .unwrap_or("")
        .trim_end_matches(['\r', '\n'])
        .to_string();
    Some((
        id.to_string(),
        author_name,
        author_email,
        timestamp,
        summary,
    ))
}

fn parse_name_status_lines(body: &str) -> Vec<PickaxeFileChange> {
    let mut files = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            continue;
        }
        let mut cols = trimmed.split('\t');
        let Some(status) = cols.next() else {
            continue;
        };
        if status.starts_with('R') || status.starts_with('C') {
            if let (Some(old_path), Some(new_path)) = (cols.next(), cols.next()) {
                files.push(PickaxeFileChange {
                    status: status.to_string(),
                    path: new_path.to_string(),
                    previous_path: Some(old_path.to_string()),
                });
            }
        } else if let Some(path) = cols.next() {
            files.push(PickaxeFileChange {
                status: status.to_string(),
                path: path.to_string(),
                previous_path: None,
            });
        }
    }
    files
}

fn parse_file_history_output(
    stdout: &str,
    default_path: &str,
    limit: usize,
) -> (Vec<FileHistoryEntry>, bool) {
    let mut entries = Vec::new();
    let mut current_path = default_path.to_string();
    for record in stdout.split(RECORD_SEP) {
        if record.trim().is_empty() {
            continue;
        }
        let (header, body) = match record.split_once('\n') {
            Some((h, b)) => (h, b),
            None => (record, ""),
        };
        let Some((id, author_name, author_email, timestamp, summary)) = parse_commit_header(header)
        else {
            continue;
        };
        let changes = parse_name_status_lines(body);
        let (path, previous_path, status) = if let Some(first) = changes.first() {
            let p = first.path.clone();
            let prev = first.previous_path.clone();
            if let Some(old) = &prev {
                current_path = old.clone();
            } else {
                current_path = p.clone();
            }
            (p, prev, first.status.clone())
        } else {
            (current_path.clone(), None, "M".to_string())
        };
        entries.push(FileHistoryEntry {
            short_id: short_oid(&id),
            id,
            author_name,
            author_email,
            timestamp,
            summary,
            path,
            previous_path,
            status,
        });
    }
    let has_more = entries.len() > limit;
    entries.truncate(limit);
    (entries, has_more)
}

fn parse_line_history_output(stdout: &str, limit: usize) -> (Vec<LineHistoryEntry>, bool) {
    let mut entries = Vec::new();
    for record in stdout.split(RECORD_SEP) {
        if record.trim().is_empty() {
            continue;
        }
        let (header, patch_raw) = match record.split_once('\n') {
            Some((h, p)) => (h, p.trim_start_matches('\n')),
            None => (record, ""),
        };
        let Some((id, author_name, author_email, timestamp, summary)) = parse_commit_header(header)
        else {
            continue;
        };
        let (patch, patch_clipped) = clip_patch(patch_raw.trim_end());
        entries.push(LineHistoryEntry {
            short_id: short_oid(&id),
            id,
            author_name,
            author_email,
            timestamp,
            summary,
            patch,
            patch_clipped,
        });
    }
    let has_more = entries.len() > limit;
    entries.truncate(limit);
    (entries, has_more)
}

fn parse_pickaxe_output(stdout: &str, limit: usize) -> (Vec<PickaxeHit>, bool) {
    let mut hits = Vec::new();
    for record in stdout.split(RECORD_SEP) {
        if record.trim().is_empty() {
            continue;
        }
        let (header, body) = match record.split_once('\n') {
            Some((h, b)) => (h, b),
            None => (record, ""),
        };
        let Some((id, author_name, author_email, timestamp, summary)) = parse_commit_header(header)
        else {
            continue;
        };
        let files = parse_name_status_lines(body);
        hits.push(PickaxeHit {
            short_id: short_oid(&id),
            id,
            author_name,
            author_email,
            timestamp,
            summary,
            files,
        });
    }
    let has_more = hits.len() > limit;
    hits.truncate(limit);
    (hits, has_more)
}

/// Unified forensic Git investigation engine.
pub struct InvestigationEngine;

impl InvestigationEngine {
    /// Rename-following file history (`git log --follow`) with pagination and
    /// space-safe literal pathspec handling.
    pub fn file_history(
        repo_path: &str,
        file_path: &str,
        options: &FileHistoryOptions,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<FileHistoryReport, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        sandbox_join(&repo, file_path)?;
        let oid = peel_commit(&repo, options.revision.as_deref())?;
        if cancelled() {
            return Ok(FileHistoryReport {
                entries: Vec::new(),
                has_more: false,
                truncated: true,
                truncated_reason: Some("cancelled".into()),
                revision: oid,
            });
        }

        let limit = clamp_max_commits(options.max_commits);
        let fetch_count = limit + 1;
        let skip = options.skip.unwrap_or(0);
        let format_arg = "--format=%x1e%H%x1f%an%x1f%ae%x1f%at%x1f%s".to_string();
        let count_arg = fetch_count.to_string();
        let skip_arg = format!("--skip={skip}");
        let spec = literal_pathspec(file_path);

        let mut args: Vec<&str> = vec![
            "-c",
            "core.quotepath=off",
            "log",
            "--no-color",
            "--date=unix",
            &format_arg,
            "--name-status",
            "-n",
            &count_arg,
        ];
        if skip > 0 {
            args.push(&skip_arg);
        }
        if options.follow {
            args.push("--follow");
        }
        args.push(&oid);
        args.push("--");
        args.push(&spec);

        let mut observer = CancelObserver {
            user_cancel: cancelled,
            user_cancelled: false,
        };
        let run = match git_cli::git_observed(
            &repo,
            &args,
            INVESTIGATION_TIMEOUT,
            MAX_INVESTIGATION_OUTPUT_BYTES,
            &mut observer,
        ) {
            Ok(run) => run,
            Err(_) if cancelled() => {
                return Ok(FileHistoryReport {
                    entries: Vec::new(),
                    has_more: false,
                    truncated: true,
                    truncated_reason: Some("cancelled".into()),
                    revision: oid,
                });
            }
            Err(err) => return Err(err),
        };

        let stdout = String::from_utf8_lossy(&run.stdout);
        let (entries, has_more) = parse_file_history_output(&stdout, file_path, limit);

        if run.cancelled || observer.user_cancelled || cancelled() {
            return Ok(FileHistoryReport {
                entries,
                has_more,
                truncated: true,
                truncated_reason: Some("cancelled".into()),
                revision: oid,
            });
        }
        if let Some(inc) = &run.incomplete {
            return Ok(FileHistoryReport {
                entries,
                has_more: true,
                truncated: true,
                truncated_reason: Some(incomplete_reason(inc)),
                revision: oid,
            });
        }
        if !run.success {
            let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
            return Err(if stderr.is_empty() {
                format!("git log --follow failed (exit {})", run.status_code).into()
            } else {
                stderr.into()
            });
        }

        Ok(FileHistoryReport {
            entries,
            has_more,
            truncated: false,
            truncated_reason: None,
            revision: oid,
        })
    }

    /// Line-range evolution history (`git log -L <start>,<end>:<file_path>`).
    pub fn line_history(
        repo_path: &str,
        file_path: &str,
        start_line: usize,
        end_line: usize,
        options: &LineHistoryOptions,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<LineHistoryReport, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        sandbox_join(&repo, file_path)?;
        if file_path
            .chars()
            .any(|c| c == '\0' || c == '\n' || c == '\r')
        {
            return Err("File path must not contain control characters".into());
        }
        if start_line == 0 || end_line < start_line {
            return Err("Line range must start at 1 or higher with end >= start".into());
        }
        let oid = peel_commit(&repo, options.revision.as_deref())?;
        if cancelled() {
            return Ok(LineHistoryReport {
                entries: Vec::new(),
                file_path: file_path.to_string(),
                start_line,
                end_line,
                has_more: false,
                truncated: true,
                truncated_reason: Some("cancelled".into()),
                revision: oid,
            });
        }

        let limit = clamp_max_commits(options.max_commits);
        let fetch_count = limit + 1;
        let skip = options.skip.unwrap_or(0);
        let format_arg = "--format=%x1e%H%x1f%an%x1f%ae%x1f%at%x1f%s";
        let count_arg = fetch_count.to_string();
        let skip_arg = format!("--skip={skip}");
        let range_arg = format!("{start_line},{end_line}:{file_path}");

        let mut args: Vec<&str> = vec![
            "-c",
            "core.quotepath=off",
            "log",
            "--no-color",
            "--date=unix",
            format_arg,
            "-n",
            &count_arg,
        ];
        if skip > 0 {
            args.push(&skip_arg);
        }
        args.push(&oid);
        args.push("-L");
        args.push(&range_arg);

        let mut observer = CancelObserver {
            user_cancel: cancelled,
            user_cancelled: false,
        };
        let run = match git_cli::git_observed(
            &repo,
            &args,
            INVESTIGATION_TIMEOUT,
            MAX_INVESTIGATION_OUTPUT_BYTES,
            &mut observer,
        ) {
            Ok(run) => run,
            Err(_) if cancelled() => {
                return Ok(LineHistoryReport {
                    entries: Vec::new(),
                    file_path: file_path.to_string(),
                    start_line,
                    end_line,
                    has_more: false,
                    truncated: true,
                    truncated_reason: Some("cancelled".into()),
                    revision: oid,
                });
            }
            Err(err) => return Err(err),
        };

        let stdout = String::from_utf8_lossy(&run.stdout);
        let (entries, has_more) = parse_line_history_output(&stdout, limit);

        if run.cancelled || observer.user_cancelled || cancelled() {
            return Ok(LineHistoryReport {
                entries,
                file_path: file_path.to_string(),
                start_line,
                end_line,
                has_more,
                truncated: true,
                truncated_reason: Some("cancelled".into()),
                revision: oid,
            });
        }
        if let Some(inc) = &run.incomplete {
            return Ok(LineHistoryReport {
                entries,
                file_path: file_path.to_string(),
                start_line,
                end_line,
                has_more: true,
                truncated: true,
                truncated_reason: Some(incomplete_reason(inc)),
                revision: oid,
            });
        }
        if !run.success {
            let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
            return Err(if stderr.is_empty() {
                format!("git log -L failed (exit {})", run.status_code).into()
            } else {
                stderr.into()
            });
        }

        Ok(LineHistoryReport {
            entries,
            file_path: file_path.to_string(),
            start_line,
            end_line,
            has_more,
            truncated: false,
            truncated_reason: None,
            revision: oid,
        })
    }

    /// Pickaxe (`-S`) or diff-regex (`-G`) search across commit history.
    pub fn pickaxe(
        repo_path: &str,
        pattern: &str,
        options: &PickaxeOptions,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<PickaxeReport, CommandError> {
        validate_pattern(pattern)?;
        let repo = validate_repo_git_safe(repo_path)?;
        let validated_path = match options.file_path.as_deref().map(str::trim) {
            Some(p) if !p.is_empty() => {
                sandbox_join(&repo, p)?;
                Some(literal_pathspec(p))
            }
            _ => None,
        };
        let oid = peel_commit(&repo, options.revision.as_deref())?;
        if cancelled() {
            return Ok(PickaxeReport {
                hits: Vec::new(),
                mode: options.mode,
                pattern: pattern.to_string(),
                has_more: false,
                truncated: true,
                truncated_reason: Some("cancelled".into()),
                revision: oid,
            });
        }

        let limit = clamp_max_commits(options.max_commits);
        let fetch_count = limit + 1;
        let skip = options.skip.unwrap_or(0);
        let format_arg = "--format=%x1e%H%x1f%an%x1f%ae%x1f%at%x1f%s";
        let count_arg = fetch_count.to_string();
        let skip_arg = format!("--skip={skip}");
        // Attach pattern directly to -S/-G so a leading '-' is never parsed as a flag.
        let search_arg = match options.mode {
            PickaxeMode::String => format!("-S{pattern}"),
            PickaxeMode::Regex => format!("-G{pattern}"),
        };

        let mut args: Vec<&str> = vec![
            "-c",
            "core.quotepath=off",
            "log",
            "--no-color",
            "--date=unix",
            format_arg,
            "--name-status",
            "-n",
            &count_arg,
        ];
        if skip > 0 {
            args.push(&skip_arg);
        }
        if options.ignore_case {
            args.push("-i");
        }
        args.push(&search_arg);
        args.push(&oid);
        if let Some(ref spec) = validated_path {
            args.push("--");
            args.push(spec);
        }

        let mut observer = CancelObserver {
            user_cancel: cancelled,
            user_cancelled: false,
        };
        let run = match git_cli::git_observed(
            &repo,
            &args,
            INVESTIGATION_TIMEOUT,
            MAX_INVESTIGATION_OUTPUT_BYTES,
            &mut observer,
        ) {
            Ok(run) => run,
            Err(_) if cancelled() => {
                return Ok(PickaxeReport {
                    hits: Vec::new(),
                    mode: options.mode,
                    pattern: pattern.to_string(),
                    has_more: false,
                    truncated: true,
                    truncated_reason: Some("cancelled".into()),
                    revision: oid,
                });
            }
            Err(err) => return Err(err),
        };

        let stdout = String::from_utf8_lossy(&run.stdout);
        let (hits, has_more) = parse_pickaxe_output(&stdout, limit);

        if run.cancelled || observer.user_cancelled || cancelled() {
            return Ok(PickaxeReport {
                hits,
                mode: options.mode,
                pattern: pattern.to_string(),
                has_more,
                truncated: true,
                truncated_reason: Some("cancelled".into()),
                revision: oid,
            });
        }
        if let Some(inc) = &run.incomplete {
            return Ok(PickaxeReport {
                hits,
                mode: options.mode,
                pattern: pattern.to_string(),
                has_more: true,
                truncated: true,
                truncated_reason: Some(incomplete_reason(inc)),
                revision: oid,
            });
        }
        if !run.success {
            let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
            return Err(if stderr.is_empty() {
                format!("git log pickaxe failed (exit {})", run.status_code).into()
            } else {
                stderr.into()
            });
        }

        Ok(PickaxeReport {
            hits,
            mode: options.mode,
            pattern: pattern.to_string(),
            has_more,
            truncated: false,
            truncated_reason: None,
            revision: oid,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_reader::GitReader;
    use crate::procguard::LockedSpawn;
    use std::fs;
    use std::process::Command;
    use tempfile::TempDir;

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let mut command = Command::new("git");
        crate::test_support::pin_git(&mut command);
        let out = command
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.invalid")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.invalid")
            .args(args)
            .output_locked()
            .expect("git command should run");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    fn init_repo() -> TempDir {
        let dir = TempDir::new().unwrap();
        run_git(dir.path(), &["init", "-b", "main"]);
        run_git(dir.path(), &["config", "user.name", "Tester"]);
        run_git(
            dir.path(),
            &["config", "user.email", "tester@example.invalid"],
        );
        dir
    }

    #[test]
    fn build_blame_args_includes_flags_and_rejects_escaping_ignore_revs() {
        let dir = init_repo();
        fs::write(dir.path().join("app.rs"), "fn main() {}\n").unwrap();
        fs::write(dir.path().join(".git-blame-ignore-revs"), "# empty\n").unwrap();

        let opts = BlameOptions {
            ignore_whitespace: true,
            detect_moved: true,
            detect_copied: true,
            ignore_revs_file: Some(".git-blame-ignore-revs".into()),
        };
        let args = build_blame_args(dir.path(), "app.rs", Some("abcdef1234"), Some(&opts)).unwrap();
        assert!(args.contains(&"-w".to_string()));
        assert!(args.contains(&"-M".to_string()));
        assert!(args.contains(&"-C".to_string()));
        assert!(args.iter().any(|a| a.starts_with("--ignore-revs-file=")));
        assert_eq!(args[args.len() - 3..], ["abcdef1234", "--", "app.rs"]);

        let escape_opts = BlameOptions {
            ignore_revs_file: Some("../outside-revs".into()),
            ..Default::default()
        };
        assert!(build_blame_args(dir.path(), "app.rs", None, Some(&escape_opts)).is_err());
    }

    #[test]
    fn file_history_follows_renames_and_supports_spaces() {
        let dir = init_repo();
        let repo_str = dir.path().to_str().unwrap();

        fs::write(dir.path().join("old notes.txt"), "line one\n").unwrap();
        run_git(dir.path(), &["add", "old notes.txt"]);
        run_git(dir.path(), &["commit", "-m", "create old notes"]);

        run_git(dir.path(), &["mv", "old notes.txt", "new notes.txt"]);
        run_git(dir.path(), &["commit", "-m", "rename notes file"]);

        fs::write(dir.path().join("new notes.txt"), "line one\nline two\n").unwrap();
        run_git(dir.path(), &["add", "new notes.txt"]);
        run_git(dir.path(), &["commit", "-m", "append line two"]);

        let report = InvestigationEngine::file_history(
            repo_str,
            "new notes.txt",
            &FileHistoryOptions {
                follow: true,
                max_commits: Some(10),
                ..Default::default()
            },
            &|| false,
        )
        .unwrap();

        assert!(!report.truncated);
        assert_eq!(report.entries.len(), 3);
        assert_eq!(report.entries[0].summary, "append line two");
        assert_eq!(report.entries[0].path, "new notes.txt");
        assert_eq!(report.entries[1].summary, "rename notes file");
        assert_eq!(
            report.entries[1].previous_path.as_deref(),
            Some("old notes.txt")
        );
        assert_eq!(report.entries[2].summary, "create old notes");
        assert_eq!(report.entries[2].path, "old notes.txt");
    }

    #[test]
    fn line_history_tracks_line_range_evolution() {
        let dir = init_repo();
        let repo_str = dir.path().to_str().unwrap();

        fs::write(
            dir.path().join("calc.rs"),
            "fn a() {}\nfn b() { 1 }\nfn c() {}\n",
        )
        .unwrap();
        run_git(dir.path(), &["add", "calc.rs"]);
        run_git(dir.path(), &["commit", "-m", "initial calc"]);

        fs::write(
            dir.path().join("calc.rs"),
            "fn a() {}\nfn b() { 2 }\nfn c() {}\n",
        )
        .unwrap();
        run_git(dir.path(), &["add", "calc.rs"]);
        run_git(dir.path(), &["commit", "-m", "update fn b"]);

        let report = InvestigationEngine::line_history(
            repo_str,
            "calc.rs",
            2,
            2,
            &LineHistoryOptions::default(),
            &|| false,
        )
        .unwrap();

        assert!(!report.truncated);
        assert_eq!(report.entries.len(), 2);
        assert_eq!(report.entries[0].summary, "update fn b");
        assert!(report.entries[0].patch.contains("+fn b() { 2 }"));
        assert_eq!(report.entries[1].summary, "initial calc");
    }

    #[test]
    fn pickaxe_finds_removed_symbol_with_s_and_g() {
        let dir = init_repo();
        let repo_str = dir.path().to_str().unwrap();

        fs::write(
            dir.path().join("lib.rs"),
            "pub fn legacy_token() -> i32 { 42 }\n",
        )
        .unwrap();
        run_git(dir.path(), &["add", "lib.rs"]);
        run_git(dir.path(), &["commit", "-m", "add legacy_token"]);

        fs::write(
            dir.path().join("lib.rs"),
            "pub fn modern_token() -> i32 { 42 }\n",
        )
        .unwrap();
        run_git(dir.path(), &["add", "lib.rs"]);
        run_git(dir.path(), &["commit", "-m", "remove legacy_token"]);

        let s_report = InvestigationEngine::pickaxe(
            repo_str,
            "legacy_token",
            &PickaxeOptions {
                mode: PickaxeMode::String,
                ..Default::default()
            },
            &|| false,
        )
        .unwrap();
        assert_eq!(s_report.hits.len(), 2);
        assert_eq!(s_report.hits[0].summary, "remove legacy_token");
        assert_eq!(s_report.hits[1].summary, "add legacy_token");

        let g_report = InvestigationEngine::pickaxe(
            repo_str,
            "legacy_.*\\(\\)",
            &PickaxeOptions {
                mode: PickaxeMode::Regex,
                ..Default::default()
            },
            &|| false,
        )
        .unwrap();
        assert_eq!(g_report.hits.len(), 2);
    }

    #[test]
    fn cancelled_queries_return_cancelled_report() {
        let dir = init_repo();
        let repo_str = dir.path().to_str().unwrap();
        fs::write(dir.path().join("a.txt"), "hello\n").unwrap();
        run_git(dir.path(), &["add", "a.txt"]);
        run_git(dir.path(), &["commit", "-m", "init"]);

        let report =
            InvestigationEngine::pickaxe(repo_str, "hello", &PickaxeOptions::default(), &|| true)
                .unwrap();
        assert!(report.truncated);
        assert_eq!(report.truncated_reason.as_deref(), Some("cancelled"));

        let line_report = InvestigationEngine::line_history(
            repo_str,
            "a.txt",
            1,
            1,
            &LineHistoryOptions::default(),
            &|| true,
        )
        .unwrap();
        assert!(line_report.truncated);
        assert_eq!(line_report.truncated_reason.as_deref(), Some("cancelled"));
    }

    #[test]
    fn filtered_blame_ignores_whitespace_reformat() {
        let dir = init_repo();
        let repo_str = dir.path().to_str().unwrap();

        fs::write(
            dir.path().join("fmt.rs"),
            "fn main() {\n    let x = 1;\n}\n",
        )
        .unwrap();
        run_git(dir.path(), &["add", "fmt.rs"]);
        run_git(dir.path(), &["commit", "-m", "original"]);
        let original_oid = run_git(dir.path(), &["rev-parse", "HEAD"])
            .trim()
            .to_string();

        fs::write(
            dir.path().join("fmt.rs"),
            "fn main() {\n        let x = 1;\n}\n",
        )
        .unwrap();
        run_git(dir.path(), &["add", "fmt.rs"]);
        run_git(dir.path(), &["commit", "-m", "reindent"]);
        let reindent_oid = run_git(dir.path(), &["rev-parse", "HEAD"])
            .trim()
            .to_string();

        let raw = GitReader::get_file_blame(repo_str, "fmt.rs", None, None).unwrap();
        assert_eq!(raw[1].commit_id, reindent_oid);

        let filtered = GitReader::get_file_blame(
            repo_str,
            "fmt.rs",
            None,
            Some(&BlameOptions {
                ignore_whitespace: true,
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(filtered[1].commit_id, original_oid);
    }
}
