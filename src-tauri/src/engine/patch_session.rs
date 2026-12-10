//! Patch session parsing, non-mutating dry-run inspection, and bounded in-memory state.
//!
//! External `.patch` and `.mbox` files are selected exclusively inside Rust via
//! `rfd::AsyncFileDialog` and stored in [`PatchSessionStore`] behind opaque IDs.
//! The webview never supplies arbitrary filesystem paths.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::engine::git_cli::{git_with_stdin, validate_repo};
use crate::engine::git_writer::validate_oid_or_revision;
use crate::ipc_error::CommandError;

/// Maximum per-file and total session size (16 MiB, matching `commands::export::MAX_EXPORT_BYTES`).
pub const MAX_PATCH_BYTES: usize = 16 * 1024 * 1024;

/// Maximum number of concurrent patch sessions kept in memory.
const MAX_SESSIONS: usize = 16;

/// Idle sessions older than this are pruned automatically.
const SESSION_IDLE_TTL: Duration = Duration::from_secs(30 * 60);

/// Maximum bytes of inline diff preview sent per patch item to the webview.
const MAX_INLINE_DIFF_BYTES: usize = 512 * 1024;

/// Maximum length of a `--subject-prefix` value.
const MAX_SUBJECT_PREFIX_CHARS: usize = 64;

/// Maximum reroll version (`-v N`) accepted for `git format-patch`.
const MAX_REROLL_VERSION: u32 = 999;

/// Dry-run applicability result for a single patch against the target repository.
///
/// Mirrored by `PatchDryRunStatus` in `src/lib/patches/types.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatchDryRunStatus {
    Clean,
    ThreeWay,
    Conflict,
}

/// How selected patches from a session should be applied.
///
/// Mirrored by `PatchApplyMode` in `src/lib/patches/types.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatchApplyMode {
    WorkingTree,
    Index,
    Mailbox,
}

/// Source selection for patch export.
///
/// Mirrored by `PatchExportSource` in `src/lib/patches/types.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatchExportSource {
    SingleCommit,
    CommitRange,
    WorkingTree,
    Staged,
}

/// Per-file diffstat parsed from `git apply --numstat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchFileStat {
    pub path: String,
    pub additions: u64,
    pub deletions: u64,
    pub binary: bool,
}

/// Summary of one parsed patch item sent to the webview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchQueueItemSummary {
    pub index: usize,
    pub source_name: String,
    pub author_name: String,
    pub author_email: String,
    pub date: String,
    pub subject: String,
    pub message_id: String,
    pub has_mailbox_headers: bool,
    pub dry_run_status: PatchDryRunStatus,
    pub dry_run_message: String,
    pub files_changed: usize,
    pub additions: u64,
    pub deletions: u64,
    pub file_stats: Vec<PatchFileStat>,
    pub diff_preview: String,
    pub truncated: bool,
    pub total_bytes: usize,
}

/// Snapshot returned when opening a patch session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchSessionSnapshot {
    pub session_id: String,
    pub repo_path: String,
    pub patches: Vec<PatchQueueItemSummary>,
    pub total_bytes: usize,
}

/// Options for previewing or exporting patches from a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchExportOptions {
    pub source: PatchExportSource,
    pub commit_id: Option<String>,
    pub base_ref: Option<String>,
    pub head_ref: Option<String>,
    pub subject_prefix: Option<String>,
    pub reroll_count: Option<u32>,
    pub cover_letter: bool,
}

/// One generated patch file entry in an export preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchExportPreviewFile {
    pub file_name: String,
    pub subject: String,
    pub files_changed: usize,
    pub additions: u64,
    pub deletions: u64,
}

/// Preview payload returned for the Export tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchExportPreview {
    pub files: Vec<PatchExportPreviewFile>,
    pub combined_patch: String,
    pub truncated: bool,
    pub total_bytes: usize,
    pub total_additions: u64,
    pub total_deletions: u64,
    pub suggested_name: String,
}

/// Outcome of applying a selected subset of patches from a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchApplyResult {
    pub applied_count: usize,
    pub mode: PatchApplyMode,
    pub stopped_on_conflict: bool,
    pub message: String,
}

/// Outcome of exporting a numbered `git format-patch` series to a folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchFolderExportResult {
    pub folder_name: String,
    pub files: Vec<String>,
}

/// Internal parsed patch entry held inside [`PatchSessionStore`].
#[derive(Debug, Clone)]
pub struct ParsedPatch {
    pub source_name: String,
    pub raw_text: String,
    pub diff_text: String,
    pub author_name: String,
    pub author_email: String,
    pub date: String,
    pub subject: String,
    pub message_id: String,
    pub has_mailbox_headers: bool,
}

#[derive(Debug, Clone)]
struct StoredPatchSession {
    repo_canonical: String,
    patches: Vec<ParsedPatch>,
    last_accessed: Instant,
}

/// Bounded in-memory store for active patch sessions keyed by opaque IDs.
#[derive(Debug, Clone, Default)]
pub struct PatchSessionStore {
    inner: Arc<Mutex<HashMap<String, StoredPatchSession>>>,
    next_id: Arc<AtomicU64>,
}

impl PatchSessionStore {
    /// Creates a new empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads, parses, dry-runs, and stores one or more patch/mbox files for `repo_path`.
    pub fn open_from_files(
        &self,
        repo_path: &str,
        paths: &[std::path::PathBuf],
    ) -> Result<PatchSessionSnapshot, CommandError> {
        let canonical = validate_repo(repo_path)?;
        if paths.is_empty() {
            return Err("Select at least one .patch or .mbox file.".into());
        }

        let mut loaded_files: Vec<(String, String)> = Vec::with_capacity(paths.len());
        let mut total_bytes: usize = 0;

        for path in paths {
            let meta = std::fs::metadata(path).map_err(|e| {
                CommandError::from(format!(
                    "Could not inspect patch file '{}': {e}",
                    file_display_name(path)
                ))
            })?;
            let file_len = usize::try_from(meta.len()).unwrap_or(usize::MAX);
            if file_len > MAX_PATCH_BYTES {
                return Err(format!(
                    "'{}' exceeds the {} MiB per-file patch limit.",
                    file_display_name(path),
                    MAX_PATCH_BYTES / (1024 * 1024)
                )
                .into());
            }
            total_bytes = total_bytes.saturating_add(file_len);
            if total_bytes > MAX_PATCH_BYTES {
                return Err(format!(
                    "Selected patch files exceed the {} MiB total session limit.",
                    MAX_PATCH_BYTES / (1024 * 1024)
                )
                .into());
            }

            let bytes = std::fs::read(path).map_err(|e| {
                CommandError::from(format!(
                    "Could not read patch file '{}': {e}",
                    file_display_name(path)
                ))
            })?;
            if bytes.len() > MAX_PATCH_BYTES {
                return Err(format!(
                    "'{}' exceeds the {} MiB per-file patch limit.",
                    file_display_name(path),
                    MAX_PATCH_BYTES / (1024 * 1024)
                )
                .into());
            }
            let text = String::from_utf8_lossy(&bytes).into_owned();
            loaded_files.push((file_display_name(path), text));
        }

        self.open_from_contents_canonical(&canonical, loaded_files)
    }

    /// Parses, dry-runs, and stores in-memory `(source_name, text)` entries.
    /// Used directly by unit tests and by [`Self::open_from_files`].
    pub fn open_from_contents(
        &self,
        repo_path: &str,
        entries: Vec<(String, String)>,
    ) -> Result<PatchSessionSnapshot, CommandError> {
        let canonical = validate_repo(repo_path)?;
        self.open_from_contents_canonical(&canonical, entries)
    }

    fn open_from_contents_canonical(
        &self,
        canonical: &Path,
        entries: Vec<(String, String)>,
    ) -> Result<PatchSessionSnapshot, CommandError> {
        let mut total_bytes: usize = 0;
        let mut parsed: Vec<ParsedPatch> = Vec::new();

        for (source_name, text) in entries {
            if text.len() > MAX_PATCH_BYTES {
                return Err(format!(
                    "'{source_name}' exceeds the {} MiB per-file patch limit.",
                    MAX_PATCH_BYTES / (1024 * 1024)
                )
                .into());
            }
            total_bytes = total_bytes.saturating_add(text.len());
            if total_bytes > MAX_PATCH_BYTES {
                return Err(format!(
                    "Selected patch files exceed the {} MiB total session limit.",
                    MAX_PATCH_BYTES / (1024 * 1024)
                )
                .into());
            }
            parsed.extend(parse_patch_or_mbox(&source_name, &text));
        }

        if parsed.is_empty() {
            return Err("No valid patches were found in the selected file(s).".into());
        }

        let mut summaries = Vec::with_capacity(parsed.len());
        for (index, item) in parsed.iter().enumerate() {
            let (dry_run_status, dry_run_message) = dry_run_patch(canonical, &item.raw_text);
            let file_stats = numstat_patch(canonical, &item.raw_text);
            let additions: u64 = file_stats.iter().map(|s| s.additions).sum();
            let deletions: u64 = file_stats.iter().map(|s| s.deletions).sum();
            let (diff_preview, truncated) = truncate_utf8(&item.diff_text, MAX_INLINE_DIFF_BYTES);
            summaries.push(PatchQueueItemSummary {
                index,
                source_name: item.source_name.clone(),
                author_name: item.author_name.clone(),
                author_email: item.author_email.clone(),
                date: item.date.clone(),
                subject: item.subject.clone(),
                message_id: item.message_id.clone(),
                has_mailbox_headers: item.has_mailbox_headers,
                dry_run_status,
                dry_run_message,
                files_changed: file_stats.len(),
                additions,
                deletions,
                file_stats,
                diff_preview,
                truncated,
                total_bytes: item.raw_text.len(),
            });
        }

        let seq = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let session_id = format!("patch-session-{seq}");
        let repo_canonical = canonical.to_string_lossy().into_owned();

        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        prune_expired_locked(&mut map, Instant::now());
        if map.len() >= MAX_SESSIONS {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, session)| session.last_accessed)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
        map.insert(
            session_id.clone(),
            StoredPatchSession {
                repo_canonical: repo_canonical.clone(),
                patches: parsed,
                last_accessed: Instant::now(),
            },
        );

        Ok(PatchSessionSnapshot {
            session_id,
            repo_path: repo_canonical,
            patches: summaries,
            total_bytes,
        })
    }

    /// Builds a combined patch/mbox payload from the selected indices of a stored session
    /// without mutating any source files on disk.
    pub fn build_selected_payload(
        &self,
        repo_path: &str,
        session_id: &str,
        selected_indices: &[usize],
        mode: PatchApplyMode,
    ) -> Result<(String, usize), CommandError> {
        let canonical = validate_repo(repo_path)?;
        let repo_canonical = canonical.to_string_lossy().into_owned();

        if selected_indices.is_empty() {
            return Err("Select at least one patch to apply.".into());
        }

        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        prune_expired_locked(&mut map, Instant::now());

        let Some(session) = map.get_mut(session_id) else {
            return Err("Patch session expired or was not found. Reload the patch file(s).".into());
        };
        if session.repo_canonical != repo_canonical {
            return Err(
                "Patch session belongs to a different repository. Reload the patch file(s).".into(),
            );
        }
        session.last_accessed = Instant::now();

        let mut seen = std::collections::HashSet::new();
        let mut combined = String::new();
        let mut count = 0usize;

        for &idx in selected_indices {
            if !seen.insert(idx) {
                continue;
            }
            let Some(item) = session.patches.get(idx) else {
                return Err(format!("Patch index {idx} is out of range.").into());
            };
            if mode == PatchApplyMode::Mailbox && !item.has_mailbox_headers {
                return Err(format!(
                    "Patch '{}' does not contain mailbox headers (From:/Subject:) required for git am. Use Working tree or Index mode instead.",
                    item.subject
                )
                .into());
            }
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            if mode == PatchApplyMode::Mailbox {
                // Ensure each patch starts with a From mbox separator so git am splits cleanly.
                if !item.raw_text.starts_with("From ") {
                    combined.push_str(
                        "From 0000000000000000000000000000000000000000 Mon Sep 17 00:00:00 2001\n",
                    );
                }
                combined.push_str(&item.raw_text);
            } else {
                combined.push_str(&item.diff_text);
            }
            if !combined.ends_with('\n') {
                combined.push('\n');
            }
            count += 1;
        }

        if count == 0 {
            return Err("Select at least one patch to apply.".into());
        }

        Ok((combined, count))
    }

    /// Explicitly removes a session by opaque ID.
    pub fn close_session(&self, session_id: &str) {
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.remove(session_id);
    }

    /// Expires all sessions associated with a repository path (called when a tab closes).
    pub fn expire_for_repo(&self, repo_path: &str) -> usize {
        let canonical = Path::new(repo_path)
            .canonicalize()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| repo_path.to_string());
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = map.len();
        map.retain(|_, session| {
            session.repo_canonical != canonical && session.repo_canonical != repo_path
        });
        before.saturating_sub(map.len())
    }

    #[cfg(test)]
    pub(crate) fn session_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

fn prune_expired_locked(map: &mut HashMap<String, StoredPatchSession>, now: Instant) {
    map.retain(|_, session| now.duration_since(session.last_accessed) <= SESSION_IDLE_TTL);
}

fn file_display_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "patch".to_string())
}

/// Validates `--subject-prefix` to prevent argument injection or control-character smuggling.
pub fn validate_subject_prefix(prefix: &str) -> Result<String, CommandError> {
    let trimmed = prefix.trim();
    if trimmed.is_empty() {
        return Err("Subject prefix cannot be empty when specified.".into());
    }
    if trimmed.starts_with('-') {
        return Err("Subject prefix must not start with '-'.".into());
    }
    if trimmed.chars().count() > MAX_SUBJECT_PREFIX_CHARS {
        return Err(format!(
            "Subject prefix must be at most {MAX_SUBJECT_PREFIX_CHARS} characters."
        )
        .into());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || matches!(c, '\0' | '\r' | '\n'))
    {
        return Err("Subject prefix contains invalid control characters.".into());
    }
    Ok(trimmed.to_string())
}

/// Validates `-v <n>` reroll version for `git format-patch`.
pub fn validate_reroll_count(reroll: u32) -> Result<u32, CommandError> {
    if reroll == 0 || reroll > MAX_REROLL_VERSION {
        return Err(format!("Reroll version must be between 1 and {MAX_REROLL_VERSION}.").into());
    }
    Ok(reroll)
}

/// Validates a full [`PatchExportOptions`] struct before constructing any git argv.
pub fn validate_export_options(options: &PatchExportOptions) -> Result<(), CommandError> {
    if let Some(ref prefix) = options.subject_prefix {
        if !prefix.trim().is_empty() {
            validate_subject_prefix(prefix)?;
        }
    }
    if let Some(reroll) = options.reroll_count {
        validate_reroll_count(reroll)?;
    }
    match options.source {
        PatchExportSource::SingleCommit => {
            let commit = options
                .commit_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CommandError::from("Select a commit to export."))?;
            validate_oid_or_revision(commit)?;
        }
        PatchExportSource::CommitRange => {
            let base = options
                .base_ref
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CommandError::from("Specify a base commit or ref for the range."))?;
            let head = options
                .head_ref
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("HEAD");
            validate_oid_or_revision(base)?;
            validate_oid_or_revision(head)?;
        }
        PatchExportSource::WorkingTree | PatchExportSource::Staged => {}
    }
    Ok(())
}

/// Splits a `.patch` or `.mbox` file into one or more [`ParsedPatch`] entries.
pub fn parse_patch_or_mbox(source_name: &str, raw: &str) -> Vec<ParsedPatch> {
    let normalized = raw.replace("\r\n", "\n");
    if normalized.trim().is_empty() {
        return Vec::new();
    }

    let chunks = split_mbox_messages(&normalized);
    let mut out = Vec::new();

    for (idx, chunk) in chunks.into_iter().enumerate() {
        if chunk.trim().is_empty() {
            continue;
        }
        let parsed = parse_single_patch(source_name, idx, &chunk);
        if !parsed.diff_text.trim().is_empty() || parsed.has_mailbox_headers {
            out.push(parsed);
        }
    }

    out
}

/// Splits mbox text at standard `From <oid|addr> ...` message boundaries.
fn split_mbox_messages(text: &str) -> Vec<String> {
    let mut messages: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut saw_from_separator = false;

    for line in text.split_inclusive('\n') {
        if is_mbox_from_separator(line) {
            if saw_from_separator && !current.trim().is_empty() {
                messages.push(std::mem::take(&mut current));
            }
            saw_from_separator = true;
        }
        current.push_str(line);
    }

    if !current.trim().is_empty() {
        messages.push(current);
    }
    messages
}

fn is_mbox_from_separator(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("From ") else {
        return false;
    };
    let mut parts = rest.split_whitespace();
    let Some(first) = parts.next() else {
        return false;
    };
    // Git format-patch emits `From <40-hex-oid> Mon Sep 17 00:00:00 2001`;
    // standard mbox emits `From user@host ...`.
    let looks_like_oid =
        first.len() >= 7 && first.len() <= 64 && first.bytes().all(|b| b.is_ascii_hexdigit());
    let looks_like_addr = first.contains('@') || first == "MAILER-DAEMON";
    (looks_like_oid || looks_like_addr) && parts.next().is_some()
}

fn parse_single_patch(source_name: &str, index: usize, chunk: &str) -> ParsedPatch {
    let mut author_name = String::new();
    let mut author_email = String::new();
    let mut date = String::new();
    let mut subject = String::new();
    let mut message_id = String::new();

    // Parse RFC 2822 / git format-patch headers up to the first blank line or `diff --git`.
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut in_headers = true;
    let mut diff_start_offset: Option<usize> = None;
    let mut offset = 0usize;

    for line in chunk.split_inclusive('\n') {
        let trimmed_end = line.trim_end_matches('\n');
        if diff_start_offset.is_none()
            && (trimmed_end.starts_with("diff --git ")
                || trimmed_end.starts_with("--- a/")
                || trimmed_end.starts_with("--- /dev/null"))
        {
            diff_start_offset = Some(offset);
            in_headers = false;
        }

        if in_headers {
            if trimmed_end.is_empty() {
                in_headers = false;
            } else if trimmed_end.starts_with("From ") && headers.is_empty() {
                // mbox envelope line, skip
            } else if (trimmed_end.starts_with(' ') || trimmed_end.starts_with('\t'))
                && !headers.is_empty()
            {
                if let Some(last) = headers.last_mut() {
                    last.1.push(' ');
                    last.1.push_str(trimmed_end.trim());
                }
            } else if let Some((key, val)) = trimmed_end.split_once(':') {
                let key_norm = key.trim().to_ascii_lowercase();
                if !key_norm.is_empty() && !key_norm.contains(' ') {
                    headers.push((key_norm, val.trim().to_string()));
                } else {
                    in_headers = false;
                }
            } else {
                in_headers = false;
            }
        }
        offset += line.len();
    }

    let mut has_from = false;
    let mut has_subject = false;
    for (k, v) in headers {
        match k.as_str() {
            "from" => {
                has_from = true;
                let (name, email) = parse_author_header(&v);
                author_name = name;
                author_email = email;
            }
            "date" => date = v,
            "subject" => {
                has_subject = true;
                subject = v;
            }
            "message-id" => message_id = v,
            _ => {}
        }
    }

    let has_mailbox_headers = has_from && has_subject;
    if subject.is_empty() {
        subject = if index == 0 {
            source_name.to_string()
        } else {
            format!("{source_name} #{}", index + 1)
        };
    }

    let diff_text = match diff_start_offset {
        Some(pos) => chunk[pos..].to_string(),
        None => chunk.to_string(),
    };

    ParsedPatch {
        source_name: source_name.to_string(),
        raw_text: chunk.to_string(),
        diff_text,
        author_name,
        author_email,
        date,
        subject,
        message_id,
        has_mailbox_headers,
    }
}

fn parse_author_header(value: &str) -> (String, String) {
    let trimmed = value.trim();
    if let (Some(lt), Some(gt)) = (trimmed.rfind('<'), trimmed.rfind('>')) {
        if lt < gt {
            let name = trimmed[..lt].trim().trim_matches('"').to_string();
            let email = trimmed[lt + 1..gt].trim().to_string();
            return (name, email);
        }
    }
    (trimmed.to_string(), String::new())
}

/// Runs non-mutating `git apply --check` (and `--3way` fallback) against `repo`.
pub fn dry_run_patch(repo: &Path, patch_text: &str) -> (PatchDryRunStatus, String) {
    if patch_text.trim().is_empty() {
        return (
            PatchDryRunStatus::Conflict,
            "Patch contains no diff hunks.".to_string(),
        );
    }

    // First check strict clean apply without mutating working tree or index.
    match git_with_stdin(repo, &["apply", "--check", "-"], patch_text.as_bytes()) {
        Ok(_) => (
            PatchDryRunStatus::Clean,
            "Applies cleanly to current tree.".to_string(),
        ),
        Err(clean_err) => {
            // Try 3-way dry-run check.
            match git_with_stdin(
                repo,
                &["apply", "--check", "--3way", "-"],
                patch_text.as_bytes(),
            ) {
                Ok(_) => (
                    PatchDryRunStatus::ThreeWay,
                    "Applies cleanly with 3-way merge.".to_string(),
                ),
                Err(three_way_err) => {
                    let msg = compact_git_error(three_way_err.message())
                        .or_else(|| compact_git_error(clean_err.message()))
                        .unwrap_or_else(|| "Patch does not apply cleanly.".to_string());
                    (PatchDryRunStatus::Conflict, msg)
                }
            }
        }
    }
}

/// Parses file stats via non-mutating `git apply --numstat -`.
pub fn numstat_patch(repo: &Path, patch_text: &str) -> Vec<PatchFileStat> {
    let Ok(bytes) = git_with_stdin(repo, &["apply", "--numstat", "-"], patch_text.as_bytes())
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    parse_numstat_output(&text)
}

pub fn parse_numstat_output(text: &str) -> Vec<PatchFileStat> {
    let mut stats = Vec::new();
    for line in text.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(add_s), Some(del_s), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let binary = add_s == "-" || del_s == "-";
        let additions = add_s.parse::<u64>().unwrap_or(0);
        let deletions = del_s.parse::<u64>().unwrap_or(0);
        stats.push(PatchFileStat {
            path: path.to_string(),
            additions,
            deletions,
            binary,
        });
    }
    stats
}

fn compact_git_error(raw: &str) -> Option<String> {
    let first = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?
        .to_string();
    Some(first)
}

pub fn truncate_utf8(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_string(), true)
}

/// Builds a [`PatchExportPreview`] from generated patch/mbox text.
pub fn build_export_preview(
    repo: &Path,
    options: &PatchExportOptions,
    combined_patch: String,
    generated_file_names: Vec<String>,
) -> PatchExportPreview {
    let total_bytes = combined_patch.len();
    let parsed = parse_patch_or_mbox("export.patch", &combined_patch);

    let mut files = Vec::new();
    let mut total_additions = 0u64;
    let mut total_deletions = 0u64;

    if parsed.is_empty() && !combined_patch.trim().is_empty() {
        let stats = numstat_patch(repo, &combined_patch);
        let additions: u64 = stats.iter().map(|s| s.additions).sum();
        let deletions: u64 = stats.iter().map(|s| s.deletions).sum();
        total_additions += additions;
        total_deletions += deletions;
        let file_name = generated_file_names
            .first()
            .cloned()
            .unwrap_or_else(|| "changes.patch".to_string());
        files.push(PatchExportPreviewFile {
            file_name,
            subject: "Local diff".to_string(),
            files_changed: stats.len(),
            additions,
            deletions,
        });
    } else {
        for (idx, item) in parsed.iter().enumerate() {
            let stats = numstat_patch(repo, &item.raw_text);
            let additions: u64 = stats.iter().map(|s| s.additions).sum();
            let deletions: u64 = stats.iter().map(|s| s.deletions).sum();
            total_additions += additions;
            total_deletions += deletions;
            let file_name = generated_file_names
                .get(idx)
                .cloned()
                .unwrap_or_else(|| format!("{:04}-patch.patch", idx + 1));
            files.push(PatchExportPreviewFile {
                file_name,
                subject: item.subject.clone(),
                files_changed: stats.len(),
                additions,
                deletions,
            });
        }
    }

    let suggested_name = match options.source {
        PatchExportSource::SingleCommit => {
            let short = options
                .commit_id
                .as_deref()
                .map(|c| c.chars().take(8).collect::<String>())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "commit".to_string());
            format!("{short}.patch")
        }
        PatchExportSource::CommitRange => {
            if let Some(v) = options.reroll_count {
                format!("v{v}-series.mbox")
            } else {
                "series.mbox".to_string()
            }
        }
        PatchExportSource::WorkingTree => "working-tree.patch".to_string(),
        PatchExportSource::Staged => "staged.patch".to_string(),
    };

    let (preview_patch, truncated) = truncate_utf8(&combined_patch, MAX_INLINE_DIFF_BYTES);

    PatchExportPreview {
        files,
        combined_patch: preview_patch,
        truncated,
        total_bytes,
        total_additions,
        total_deletions,
        suggested_name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    fn git(dir: &Path, args: &[&str]) {
        let mut cmd = std::process::Command::new("git");
        crate::test_support::pin_git(&mut cmd);
        let out = cmd
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Patch Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Patch Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .output_locked()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        git(dir.path(), &["init", "-b", "main"]);
        git(dir.path(), &["config", "user.name", "Patch Tester"]);
        git(dir.path(), &["config", "user.email", "tester@example.com"]);
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(dir.path());
        std::fs::write(dir.path().join("hello.txt"), "line1\nline2\n").unwrap();
        git(dir.path(), &["add", "hello.txt"]);
        git(dir.path(), &["commit", "-m", "initial commit"]);
        dir
    }

    #[test]
    fn parses_multi_patch_mbox_with_folded_subject() {
        let mbox = "\
From 1111111111111111111111111111111111111111 Mon Sep 17 00:00:00 2001
From: Alice Example <alice@example.com>
Date: Mon, 1 Jan 2026 10:00:00 +0000
Subject: [PATCH 1/2] first patch
 with folded line
Message-Id: <1@example.com>

---
 a.txt | 1 +
 1 file changed, 1 insertion(+)

diff --git a/a.txt b/a.txt
new file mode 100644
--- /dev/null
+++ b/a.txt
@@ -0,0 +1 @@
+one
From 2222222222222222222222222222222222222222 Mon Sep 17 00:00:00 2001
From: Bob Example <bob@example.com>
Date: Mon, 1 Jan 2026 11:00:00 +0000
Subject: [PATCH 2/2] second patch

diff --git a/b.txt b/b.txt
new file mode 100644
--- /dev/null
+++ b/b.txt
@@ -0,0 +1 @@
+two
";
        let items = parse_patch_or_mbox("series.mbox", mbox);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].author_name, "Alice Example");
        assert_eq!(items[0].author_email, "alice@example.com");
        assert_eq!(items[0].subject, "[PATCH 1/2] first patch with folded line");
        assert_eq!(items[0].message_id, "<1@example.com>");
        assert!(items[0].has_mailbox_headers);
        assert!(items[0].diff_text.starts_with("diff --git a/a.txt b/a.txt"));

        assert_eq!(items[1].author_name, "Bob Example");
        assert_eq!(items[1].subject, "[PATCH 2/2] second patch");
        assert!(items[1].has_mailbox_headers);
        assert!(items[1].diff_text.starts_with("diff --git a/b.txt b/b.txt"));
    }

    #[test]
    fn validates_format_patch_flags_against_injection() {
        assert!(validate_subject_prefix("RFC PATCH").is_ok());
        assert!(validate_subject_prefix("-evil").is_err());
        assert!(validate_subject_prefix("bad\nline").is_err());
        assert!(validate_subject_prefix(&"a".repeat(65)).is_err());

        assert!(validate_reroll_count(2).is_ok());
        assert!(validate_reroll_count(0).is_err());
        assert!(validate_reroll_count(1000).is_err());
    }

    #[test]
    fn enforces_byte_cap_and_expires_sessions_for_closed_repo() {
        let dir = init_repo();
        let repo = dir.path().to_string_lossy().into_owned();
        let store = PatchSessionStore::new();

        let huge = "a".repeat(MAX_PATCH_BYTES + 1);
        let err = store
            .open_from_contents(&repo, vec![("huge.patch".into(), huge)])
            .expect_err("over cap must fail");
        assert!(err.message().contains("16 MiB"), "{}", err.message());

        let valid_patch = "\
From 1111111111111111111111111111111111111111 Mon Sep 17 00:00:00 2001
From: Patch Tester <tester@example.com>
Date: Mon, 1 Jan 2026 10:00:00 +0000
Subject: [PATCH] add note

diff --git a/note.txt b/note.txt
new file mode 100644
--- /dev/null
+++ b/note.txt
@@ -0,0 +1 @@
+hello
";
        let snap = store
            .open_from_contents(&repo, vec![("note.patch".into(), valid_patch.into())])
            .expect("open session");
        assert_eq!(snap.patches.len(), 1);
        assert_eq!(snap.patches[0].dry_run_status, PatchDryRunStatus::Clean);
        assert_eq!(snap.patches[0].additions, 1);
        assert_eq!(store.session_count(), 1);

        let expired = store.expire_for_repo(&repo);
        assert_eq!(expired, 1);
        assert_eq!(store.session_count(), 0);
    }

    #[test]
    fn dry_run_detects_conflict_and_selection_excludes_unchecked_patch() {
        let dir = init_repo();
        let repo = dir.path().to_string_lossy().into_owned();
        let store = PatchSessionStore::new();

        let mbox = "\
From 1111111111111111111111111111111111111111 Mon Sep 17 00:00:00 2001
From: Patch Tester <tester@example.com>
Date: Mon, 1 Jan 2026 10:00:00 +0000
Subject: [PATCH 1/2] clean new file

diff --git a/clean.txt b/clean.txt
new file mode 100644
--- /dev/null
+++ b/clean.txt
@@ -0,0 +1 @@
+clean
From 2222222222222222222222222222222222222222 Mon Sep 17 00:00:00 2001
From: Patch Tester <tester@example.com>
Date: Mon, 1 Jan 2026 11:00:00 +0000
Subject: [PATCH 2/2] conflicting edit

diff --git a/hello.txt b/hello.txt
--- a/hello.txt
+++ b/hello.txt
@@ -1,2 +1,2 @@
-nonexistent
+changed
 line2
";
        let snap = store
            .open_from_contents(&repo, vec![("series.mbox".into(), mbox.into())])
            .expect("open");
        assert_eq!(snap.patches.len(), 2);
        assert_eq!(snap.patches[0].dry_run_status, PatchDryRunStatus::Clean);
        assert_eq!(snap.patches[1].dry_run_status, PatchDryRunStatus::Conflict);

        // Selecting only index 0 excludes index 1 cleanly.
        let (payload, count) = store
            .build_selected_payload(&repo, &snap.session_id, &[0], PatchApplyMode::WorkingTree)
            .expect("payload");
        assert_eq!(count, 1);
        assert!(payload.contains("clean.txt"));
        assert!(!payload.contains("nonexistent"));
    }
}
