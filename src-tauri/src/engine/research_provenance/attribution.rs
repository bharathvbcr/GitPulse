//! Rewrite-resilient hunk attribution projected from `turn_checkpoint`
//! snapshots onto committed hunks (Study 004, Requirement 2).
//!
//! Follows `CodeShovel` (ICSE 2021) and `TrajMark` (arXiv:2609.10416):
//! - Ownership attribution lives under `refs/notes/waylode/attribution`,
//!   completely decoupled from tamper-sensitive verification attestations
//!   (`refs/notes/waylode/attestation`).
//! - Attribution stores normalized line/hunk content fingerprints so it can be
//!   projected onto commits and re-matched across clones, rebases, squashes,
//!   cherry-picks, and mixed human+agent commits without relying on local
//!   reflog timing.

use super::dsse::sha256_hex;
use crate::engine::git_cli::{git, git_captured};
use crate::engine::turn_checkpoint::TURN_REF_PREFIX;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// Git notes ref for rewrite-resilient hunk attribution records.
pub const ATTRIBUTION_NOTES_REF: &str = "refs/notes/waylode/attribution";

/// Who authored a committed hunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    Agent,
    Human,
    Unknown,
}

impl ActorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Human => "human",
            Self::Unknown => "unknown",
        }
    }
}

/// Attribution metadata for one contiguous added/modified hunk in a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HunkAttribution {
    pub start_line: usize,
    pub end_line: usize,
    pub actor: ActorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_ref: Option<String>,
    /// Normalized hunk content SHA-256 fingerprint (whitespace-normalized).
    pub hunk_fingerprint: String,
    /// Per-line normalized SHA-256 fingerprints for rewrite-resilient matching.
    pub line_fingerprints: Vec<String>,
    /// Fraction of lines in this hunk matched to a turn checkpoint (`0.0..=1.0`).
    pub match_ratio_bps: u16,
}

/// Per-file hunk attributions within a commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileAttribution {
    pub path: String,
    pub hunks: Vec<HunkAttribution>,
}

/// Commit-level hunk attribution note stored under `refs/notes/waylode/attribution`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HunkAttributionNote {
    pub schema_version: u32,
    pub commit_sha: String,
    pub tree_oid: String,
    pub files: Vec<FileAttribution>,
}

impl HunkAttributionNote {
    /// Looks up the attribution for a specific `(file_path, line_no)`.
    pub fn attribution_for_line(
        &self,
        file_path: &str,
        line_no: usize,
    ) -> Option<&HunkAttribution> {
        let file = self.files.iter().find(|f| f.path == file_path)?;
        file.hunks
            .iter()
            .find(|h| line_no >= h.start_line && line_no <= h.end_line)
    }

    /// Deterministic SHA-256 digest of this attribution note for cross-linking
    /// in a verification attestation predicate.
    pub fn digest_hex(&self) -> Result<String, CommandError> {
        let bytes = serde_json::to_vec(self)
            .map_err(|e| CommandError::from(format!("serialize attribution note: {e}")))?;
        Ok(sha256_hex(&bytes))
    }
}

/// A parsed added hunk from `git diff -U0`.
#[derive(Debug, Clone)]
pub(crate) struct DiffHunk {
    pub path: String,
    pub start_line: usize,
    pub lines: Vec<String>,
}

/// Normalizes a source line for CodeShovel/TrajMark-style rewrite-resilient
/// fingerprinting: trims leading/trailing horizontal whitespace and collapses
/// internal runs of spaces/tabs.
pub fn normalize_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_ws = false;
    for ch in line.trim().chars() {
        if ch == ' ' || ch == '\t' {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    out
}

/// SHA-256 fingerprint of a normalized source line.
pub fn line_fingerprint(line: &str) -> String {
    sha256_hex(normalize_line(line).as_bytes())
}

/// SHA-256 fingerprint of a slice of normalized source lines.
pub fn hunk_fingerprint(lines: &[String]) -> String {
    let mut joined = String::new();
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            joined.push('\n');
        }
        joined.push_str(&normalize_line(line));
    }
    sha256_hex(joined.as_bytes())
}

/// Parses `git diff -U0 --no-color --no-ext-diff` output into added [`DiffHunk`]s.
pub(crate) fn parse_unified_zero_added_hunks(diff_text: &str) -> Vec<DiffHunk> {
    let mut hunks = Vec::new();
    let mut current_path: Option<String> = None;
    let mut current_hunk: Option<DiffHunk> = None;

    for raw in diff_text.lines() {
        if let Some(rest) = raw.strip_prefix("+++ b/") {
            if let Some(h) = current_hunk.take() {
                if !h.lines.is_empty() {
                    hunks.push(h);
                }
            }
            current_path = Some(rest.to_string());
        } else if raw.starts_with("+++ /dev/null") {
            if let Some(h) = current_hunk.take() {
                if !h.lines.is_empty() {
                    hunks.push(h);
                }
            }
            current_path = None;
        } else if raw.starts_with("@@ ") {
            if let Some(h) = current_hunk.take() {
                if !h.lines.is_empty() {
                    hunks.push(h);
                }
            }
            if let (Some(path), Some(start_line)) = (&current_path, parse_hunk_new_start(raw)) {
                current_hunk = Some(DiffHunk {
                    path: path.clone(),
                    start_line,
                    lines: Vec::new(),
                });
            }
        } else if let Some(added) = raw.strip_prefix('+') {
            if !raw.starts_with("+++") {
                if let Some(h) = current_hunk.as_mut() {
                    h.lines.push(added.to_string());
                }
            }
        }
    }
    if let Some(h) = current_hunk.take() {
        if !h.lines.is_empty() {
            hunks.push(h);
        }
    }
    hunks
}

fn parse_hunk_new_start(header: &str) -> Option<usize> {
    // Format: @@ -a[,b] +c[,d] @@
    let plus_part = header.split('+').nth(1)?;
    let num_part = plus_part.split([',', ' ']).next()?;
    let start: usize = num_part.parse().ok()?;
    Some(start.max(1))
}

/// Metadata extracted from a single `refs/gitpulse/turns/*` checkpoint commit.
#[derive(Debug, Clone)]
struct TurnCheckpointInfo {
    ref_name: String,
    commit_oid: String,
    session_id: String,
}

/// Enumerates all `refs/gitpulse/turns/*` checkpoints in `repo` (newest first).
fn list_all_turn_checkpoints(repo: &Path) -> Result<Vec<TurnCheckpointInfo>, CommandError> {
    let run = git_captured(
        repo,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)\t%(objectname)",
            TURN_REF_PREFIX,
        ],
    )?;
    if !run.success {
        return Ok(Vec::new());
    }
    let stdout = String::from_utf8_lossy(&run.stdout);
    let mut out = Vec::new();
    for line in stdout.lines() {
        let mut parts = line.splitn(2, '\t');
        let Some(ref_name) = parts.next() else {
            continue;
        };
        let Some(commit_oid) = parts.next() else {
            continue;
        };
        if ref_name.is_empty() || commit_oid.is_empty() {
            continue;
        }
        let body = git_captured(repo, &["show", "-s", "--format=%B", commit_oid])?;
        let session_id = parse_checkpoint_session_id(&String::from_utf8_lossy(&body.stdout))
            .unwrap_or_else(|| "unknown-session".to_string());
        out.push(TurnCheckpointInfo {
            ref_name: ref_name.to_string(),
            commit_oid: commit_oid.to_string(),
            session_id,
        });
    }
    Ok(out)
}

fn parse_checkpoint_session_id(message: &str) -> Option<String> {
    for line in message.lines() {
        if let Some(rest) = line.strip_prefix("Waylode-Session:") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        if let Some(rest) = line.strip_prefix("GitPulse-Session:") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Reads the added hunks introduced by `commit_sha` relative to its first parent
/// (or empty tree for a root commit).
pub(crate) fn commit_added_hunks(
    repo: &Path,
    commit_sha: &str,
) -> Result<Vec<DiffHunk>, CommandError> {
    if commit_sha.starts_with('-') {
        return Err("refusing option-like commit sha".into());
    }
    let run = git_captured(
        repo,
        &[
            "diff-tree",
            "--root",
            "-p",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            "--no-commit-id",
            commit_sha,
        ],
    )?;
    if !run.success {
        return Err(format!(
            "git diff-tree failed for {commit_sha}: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }
    Ok(parse_unified_zero_added_hunks(&String::from_utf8_lossy(
        &run.stdout,
    )))
}

/// Resolves the `tree_oid` of `commit_sha`.
pub fn resolve_commit_tree_oid(repo: &Path, commit_sha: &str) -> Result<String, CommandError> {
    if commit_sha.starts_with('-') {
        return Err("refusing option-like commit sha".into());
    }
    let spec = format!("{commit_sha}^{{tree}}");
    let run = git_captured(repo, &["rev-parse", "--verify", &spec])?;
    if !run.success {
        return Err(format!(
            "cannot resolve tree OID for {commit_sha}: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&run.stdout).trim().to_string())
}

/// Projects `turn_checkpoint` snapshots (and any prior rewrite-resilient
/// attribution notes in `refs/notes/waylode/attribution`) onto the hunks added
/// by `commit_sha`.
///
/// Each added line fingerprint is matched against:
/// 1. Turn checkpoints under `refs/gitpulse/turns/*` (primary source of truth).
/// 2. Existing notes under `refs/notes/waylode/attribution` (enables
///    rewrite-resilient carry-over across clones, rebases, squashes, and
///    cherry-picks even when local turn checkpoint refs are no longer present).
pub fn project_commit_attribution(
    repo: &Path,
    commit_sha: &str,
) -> Result<HunkAttributionNote, CommandError> {
    let tree_oid = resolve_commit_tree_oid(repo, commit_sha)?;
    let commit_hunks = commit_added_hunks(repo, commit_sha)?;

    // Map normalized line fingerprint -> (session_id, checkpoint_ref)
    let mut line_index: HashMap<String, (String, Option<String>)> = HashMap::new();
    // Secondary index: (path, line_fp) for higher precision when identical short lines exist.
    let mut path_line_index: HashMap<(String, String), (String, Option<String>)> = HashMap::new();

    // 1. Index existing attribution notes (rewrite-resilient carry-over for clones/rebases/squashes).
    for prior in list_existing_attribution_notes(repo)? {
        if prior.commit_sha == commit_sha {
            continue;
        }
        for file in prior.files {
            for hunk in file.hunks {
                if hunk.actor == ActorKind::Agent {
                    if let Some(session_id) = hunk.session_id {
                        for fp in hunk.line_fingerprints {
                            path_line_index
                                .entry((file.path.clone(), fp.clone()))
                                .or_insert_with(|| {
                                    (session_id.clone(), hunk.checkpoint_ref.clone())
                                });
                            line_index.entry(fp).or_insert_with(|| {
                                (session_id.clone(), hunk.checkpoint_ref.clone())
                            });
                        }
                    }
                }
            }
        }
    }

    // 2. Index turn_checkpoint snapshots (takes precedence over carried notes).
    let checkpoints = list_all_turn_checkpoints(repo)?;
    for cp in &checkpoints {
        let cp_hunks = match commit_added_hunks(repo, &cp.commit_oid) {
            Ok(h) => h,
            Err(_) => continue,
        };
        for h in cp_hunks {
            for line in &h.lines {
                let norm = normalize_line(line);
                if norm.is_empty() {
                    continue;
                }
                let fp = sha256_hex(norm.as_bytes());
                path_line_index
                    .entry((h.path.clone(), fp.clone()))
                    .or_insert_with(|| (cp.session_id.clone(), Some(cp.ref_name.clone())));
                line_index
                    .entry(fp)
                    .or_insert_with(|| (cp.session_id.clone(), Some(cp.ref_name.clone())));
            }
        }
    }

    let mut by_file: BTreeMap<String, Vec<HunkAttribution>> = BTreeMap::new();
    for h in commit_hunks {
        // Classify each added line individually so adjacent agent and human
        // edits inside one contiguous unified-diff hunk are cleanly separated
        // into homogeneous sub-hunks (TrajMark fine-grained attribution).
        struct LineClass {
            line: String,
            fp: String,
            actor: ActorKind,
            session_id: Option<String>,
            checkpoint_ref: Option<String>,
            matched: bool,
        }

        let mut classified: Vec<LineClass> = Vec::with_capacity(h.lines.len());
        for line in &h.lines {
            let norm = normalize_line(line);
            let fp = sha256_hex(norm.as_bytes());
            if !norm.is_empty() {
                if let Some((sid, cp_ref)) = path_line_index
                    .get(&(h.path.clone(), fp.clone()))
                    .or_else(|| line_index.get(&fp))
                {
                    classified.push(LineClass {
                        line: line.clone(),
                        fp,
                        actor: ActorKind::Agent,
                        session_id: Some(sid.clone()),
                        checkpoint_ref: cp_ref.clone(),
                        matched: true,
                    });
                    continue;
                }
            }
            classified.push(LineClass {
                line: line.clone(),
                fp,
                actor: ActorKind::Human,
                session_id: None,
                checkpoint_ref: None,
                matched: false,
            });
        }

        // Group contiguous lines with the same (actor, session_id) into sub-hunks.
        let mut idx = 0usize;
        while idx < classified.len() {
            let start = idx;
            let actor = classified[idx].actor;
            let session_id = classified[idx].session_id.clone();
            let checkpoint_ref = classified[idx].checkpoint_ref.clone();
            idx += 1;
            while idx < classified.len()
                && classified[idx].actor == actor
                && classified[idx].session_id == session_id
            {
                idx += 1;
            }
            let slice = &classified[start..idx];
            let lines_vec: Vec<String> = slice.iter().map(|c| c.line.clone()).collect();
            let line_fps: Vec<String> = slice.iter().map(|c| c.fp.clone()).collect();
            let matched = slice.iter().filter(|c| c.matched).count();
            let match_ratio_bps = if slice.is_empty() {
                0
            } else {
                ((matched * 10_000) / slice.len()) as u16
            };
            let start_line = h.start_line + start;
            let end_line = start_line + slice.len().saturating_sub(1);
            by_file
                .entry(h.path.clone())
                .or_default()
                .push(HunkAttribution {
                    start_line,
                    end_line,
                    actor,
                    session_id,
                    checkpoint_ref,
                    hunk_fingerprint: hunk_fingerprint(&lines_vec),
                    line_fingerprints: line_fps,
                    match_ratio_bps,
                });
        }
    }

    let files = by_file
        .into_iter()
        .map(|(path, hunks)| FileAttribution { path, hunks })
        .collect();

    Ok(HunkAttributionNote {
        schema_version: 1,
        commit_sha: commit_sha.to_string(),
        tree_oid,
        files,
    })
}

/// Lists all existing attribution notes stored under `refs/notes/waylode/attribution`.
fn list_existing_attribution_notes(repo: &Path) -> Result<Vec<HunkAttributionNote>, CommandError> {
    let ref_arg = format!("--ref={ATTRIBUTION_NOTES_REF}");
    let run = git_captured(repo, &["notes", &ref_arg, "list"])?;
    if !run.success {
        return Ok(Vec::new());
    }
    let stdout = String::from_utf8_lossy(&run.stdout);
    let mut notes = Vec::new();
    for line in stdout.lines() {
        let mut parts = line.split_whitespace();
        let Some(blob_oid) = parts.next() else {
            continue;
        };
        let blob = git_captured(repo, &["cat-file", "-p", blob_oid])?;
        if blob.success {
            if let Ok(note) = serde_json::from_slice::<HunkAttributionNote>(&blob.stdout) {
                notes.push(note);
            }
        }
    }
    Ok(notes)
}

/// Writes `note` under `refs/notes/waylode/attribution` for `commit_sha`.
pub fn write_attribution_note(
    repo: &Path,
    commit_sha: &str,
    note: &HunkAttributionNote,
) -> Result<(), CommandError> {
    if commit_sha.starts_with('-') {
        return Err("refusing option-like commit sha".into());
    }
    let payload = serde_json::to_string(note)
        .map_err(|e| CommandError::from(format!("serialize attribution note: {e}")))?;
    let ref_arg = format!("--ref={ATTRIBUTION_NOTES_REF}");
    git(
        repo,
        &["notes", &ref_arg, "add", "-f", "-m", &payload, commit_sha],
    )
    .map(|_| ())
    .map_err(|e| e.wrap(|m| format!("write attribution note failed: {m}")))
}

/// Reads a `HunkAttributionNote` from `refs/notes/waylode/attribution` for `commit_sha`.
pub fn read_attribution_note(
    repo: &Path,
    commit_sha: &str,
) -> Result<Option<HunkAttributionNote>, CommandError> {
    if commit_sha.starts_with('-') {
        return Err("refusing option-like commit sha".into());
    }
    let ref_arg = format!("--ref={ATTRIBUTION_NOTES_REF}");
    let run = git_captured(repo, &["notes", &ref_arg, "show", commit_sha])?;
    if !run.success {
        let stderr = String::from_utf8_lossy(&run.stderr);
        if stderr.contains("no note found") {
            return Ok(None);
        }
        return Err(format!("read attribution note failed: {}", stderr.trim()).into());
    }
    serde_json::from_slice::<HunkAttributionNote>(&run.stdout)
        .map(Some)
        .map_err(|e| CommandError::from(format!("decode attribution note failed: {e}")))
}
