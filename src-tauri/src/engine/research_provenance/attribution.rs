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
    parent_oid: Option<String>,
    committer_time: i64,
    session_id: String,
}

/// Enumerates all `refs/gitpulse/turns/*` checkpoints in `repo` (oldest first)
/// with parent OID and committer timestamp so successive snapshots sharing a
/// base commit can be diffed incrementally.
fn list_all_turn_checkpoints(repo: &Path) -> Result<Vec<TurnCheckpointInfo>, CommandError> {
    let run = git_captured(
        repo,
        &[
            "for-each-ref",
            "--sort=committerdate",
            "--format=%(refname)\t%(objectname)\t%(parent)\t%(committerdate:unix)",
            TURN_REF_PREFIX,
        ],
    )?;
    if !run.success {
        return Ok(Vec::new());
    }
    let stdout = String::from_utf8_lossy(&run.stdout);
    let mut out = Vec::new();
    for line in stdout.lines() {
        let mut parts = line.splitn(4, '\t');
        let Some(ref_name) = parts.next() else {
            continue;
        };
        let Some(commit_oid) = parts.next() else {
            continue;
        };
        let parent_raw = parts.next().unwrap_or("").trim();
        let parent_oid = parent_raw
            .split_whitespace()
            .next()
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let committer_time = parts
            .next()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        if ref_name.is_empty() || commit_oid.is_empty() {
            continue;
        }
        let body = git_captured(repo, &["show", "-s", "--format=%B", commit_oid])?;
        let session_id = parse_checkpoint_session_id(&String::from_utf8_lossy(&body.stdout))
            .unwrap_or_else(|| "unknown-session".to_string());
        out.push(TurnCheckpointInfo {
            ref_name: ref_name.to_string(),
            commit_oid: commit_oid.to_string(),
            parent_oid,
            committer_time,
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

/// Resolves any revision expression (e.g. `HEAD`, branch, tag, short SHA) to
/// an immutable full commit OID.
pub fn resolve_commit_oid(repo: &Path, rev: &str) -> Result<String, CommandError> {
    if rev.starts_with('-') {
        return Err("refusing option-like commit revision".into());
    }
    let spec = format!("{rev}^{{commit}}");
    let run = git_captured(repo, &["rev-parse", "--verify", &spec])?;
    if !run.success {
        return Err(format!(
            "cannot resolve commit OID for {rev}: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&run.stdout).trim().to_string())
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

/// Diffs two specific commits (`from_oid..to_oid`) and returns added hunks.
fn diff_between_commits(
    repo: &Path,
    from_oid: &str,
    to_oid: &str,
) -> Result<Vec<DiffHunk>, CommandError> {
    let run = git_captured(
        repo,
        &[
            "diff-tree",
            "-p",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            "--no-commit-id",
            from_oid,
            to_oid,
        ],
    )?;
    if !run.success {
        return Err(format!(
            "git diff-tree {from_oid} {to_oid} failed: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }
    Ok(parse_unified_zero_added_hunks(&String::from_utf8_lossy(
        &run.stdout,
    )))
}

/// Detects renamed files (`new_path -> old_path`) introduced by `commit_sha`
/// so attribution lookup can follow renames without unconstrained cross-file
/// single-line matching.
fn commit_rename_map(repo: &Path, commit_sha: &str) -> HashMap<String, String> {
    let mut renames = HashMap::new();
    let Ok(run) = git_captured(
        repo,
        &[
            "diff-tree",
            "--root",
            "-M",
            "--name-status",
            "--no-commit-id",
            "-r",
            commit_sha,
        ],
    ) else {
        return renames;
    };
    if !run.success {
        return renames;
    }
    for line in String::from_utf8_lossy(&run.stdout).lines() {
        let mut parts = line.split('\t');
        let Some(status) = parts.next() else {
            continue;
        };
        if status.starts_with('R') {
            if let (Some(old_path), Some(new_path)) = (parts.next(), parts.next()) {
                renames.insert(new_path.to_string(), old_path.to_string());
            }
        }
    }
    renames
}

/// Attribution match recorded in the lookup indices.
#[derive(Debug, Clone)]
enum LineOwner {
    Agent {
        session_id: String,
        checkpoint_ref: Option<String>,
    },
    /// Multiple sessions produced indistinguishable snapshots at the same
    /// timestamp; ownership cannot be reliably assigned to a single session.
    Ambiguous,
}

/// Projects `turn_checkpoint` snapshots (and any prior rewrite-resilient
/// attribution notes in `refs/notes/waylode/attribution`) onto the hunks added
/// by `commit_sha`.
///
/// Each added line fingerprint is matched against:
/// 1. Turn checkpoints under `refs/gitpulse/turns/*` (primary source of truth),
///    diffed incrementally in chronological order per base parent commit so a
///    later session's snapshot does not steal lines created by an earlier
///    session.
/// 2. Existing notes under `refs/notes/waylode/attribution` (enables
///    rewrite-resilient carry-over across clones, rebases, squashes, and
///    cherry-picks even when local turn checkpoint refs are no longer present).
///
/// Cross-path matches require corroborating evidence (a Git-detected rename or
/// a matching multi-line hunk fingerprint with >= 2 non-empty lines) so common
/// single lines like `}` in unrelated files are never misattributed.
pub fn project_commit_attribution(
    repo: &Path,
    commit_sha: &str,
) -> Result<HunkAttributionNote, CommandError> {
    let resolved_sha = resolve_commit_oid(repo, commit_sha)?;
    let tree_oid = resolve_commit_tree_oid(repo, &resolved_sha)?;
    let commit_hunks = commit_added_hunks(repo, &resolved_sha)?;
    let rename_map = commit_rename_map(repo, &resolved_sha);

    // Primary index: (path, normalized_line_fp) -> owner
    let mut path_line_index: HashMap<(String, String), LineOwner> = HashMap::new();
    // Corroborated cross-path index: multi-line hunk_fingerprint (>= 2 non-empty lines) -> owner
    let mut multi_line_hunk_index: HashMap<String, LineOwner> = HashMap::new();

    // 1. Index turn_checkpoint snapshots first (primary source of truth).
    // Group checkpoints by parent commit and process chronologically so
    // successive snapshots on the same HEAD parent are diffed incrementally.
    let checkpoints = list_all_turn_checkpoints(repo)?;
    let mut by_parent: BTreeMap<String, Vec<TurnCheckpointInfo>> = BTreeMap::new();
    for cp in checkpoints {
        let key = cp.parent_oid.clone().unwrap_or_default();
        by_parent.entry(key).or_default().push(cp);
    }

    for (_parent_key, mut group) in by_parent {
        group.sort_by(|a, b| {
            a.committer_time
                .cmp(&b.committer_time)
                .then_with(|| a.ref_name.cmp(&b.ref_name))
        });

        let mut prev_oid: Option<String> = None;
        let mut prev_time: Option<i64> = None;
        let mut prev_session: Option<String> = None;

        for cp in &group {
            // If two different sessions share the exact same parent and
            // committer timestamp, we cannot distinguish which wrote shared
            // lines first: diff both against their parent and mark collisions
            // as Ambiguous.
            let same_ts_diff_session = prev_time == Some(cp.committer_time)
                && prev_session.as_deref() != Some(cp.session_id.as_str());

            let cp_hunks = if same_ts_diff_session {
                commit_added_hunks(repo, &cp.commit_oid)
            } else if let Some(prev) = &prev_oid {
                diff_between_commits(repo, prev, &cp.commit_oid)
                    .or_else(|_| commit_added_hunks(repo, &cp.commit_oid))
            } else {
                commit_added_hunks(repo, &cp.commit_oid)
            };

            let Ok(hunks) = cp_hunks else {
                continue;
            };

            for h in hunks {
                let mut non_empty_count = 0usize;
                for line in &h.lines {
                    let norm = normalize_line(line);
                    if norm.is_empty() {
                        continue;
                    }
                    non_empty_count += 1;
                    let fp = sha256_hex(norm.as_bytes());
                    let key = (h.path.clone(), fp);
                    match path_line_index.get_mut(&key) {
                        None => {
                            path_line_index.insert(
                                key,
                                LineOwner::Agent {
                                    session_id: cp.session_id.clone(),
                                    checkpoint_ref: Some(cp.ref_name.clone()),
                                },
                            );
                        }
                        Some(existing) if same_ts_diff_session => {
                            if let LineOwner::Agent { session_id, .. } = existing {
                                if session_id != &cp.session_id {
                                    *existing = LineOwner::Ambiguous;
                                }
                            }
                        }
                        Some(_) => {
                            // Earliest checkpoint keeps ownership.
                        }
                    }
                }
                if non_empty_count >= 2 {
                    let hfp = hunk_fingerprint(&h.lines);
                    multi_line_hunk_index
                        .entry(hfp)
                        .or_insert_with(|| LineOwner::Agent {
                            session_id: cp.session_id.clone(),
                            checkpoint_ref: Some(cp.ref_name.clone()),
                        });
                }
            }

            prev_oid = Some(cp.commit_oid.clone());
            prev_time = Some(cp.committer_time);
            prev_session = Some(cp.session_id.clone());
        }
    }

    // 2. Index existing attribution notes (rewrite-resilient carry-over for
    // clones/rebases/squashes; does not overwrite turn-checkpoint entries).
    for prior in list_existing_attribution_notes(repo)? {
        if prior.commit_sha == resolved_sha {
            continue;
        }
        for file in prior.files {
            for hunk in file.hunks {
                if hunk.actor == ActorKind::Agent {
                    if let Some(session_id) = hunk.session_id {
                        let non_empty_fps = hunk.line_fingerprints.len();
                        for fp in hunk.line_fingerprints {
                            path_line_index
                                .entry((file.path.clone(), fp))
                                .or_insert_with(|| LineOwner::Agent {
                                    session_id: session_id.clone(),
                                    checkpoint_ref: hunk.checkpoint_ref.clone(),
                                });
                        }
                        if non_empty_fps >= 2 {
                            multi_line_hunk_index
                                .entry(hunk.hunk_fingerprint)
                                .or_insert_with(|| LineOwner::Agent {
                                    session_id: session_id.clone(),
                                    checkpoint_ref: hunk.checkpoint_ref.clone(),
                                });
                        }
                    }
                }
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

        let rename_old_path = rename_map.get(&h.path);
        let non_empty_in_hunk = h
            .lines
            .iter()
            .filter(|l| !normalize_line(l).is_empty())
            .count();
        let corroborated_hunk_owner = if non_empty_in_hunk >= 2 {
            multi_line_hunk_index.get(&hunk_fingerprint(&h.lines))
        } else {
            None
        };

        let mut classified: Vec<LineClass> = Vec::with_capacity(h.lines.len());
        for line in &h.lines {
            let norm = normalize_line(line);
            let fp = sha256_hex(norm.as_bytes());
            if !norm.is_empty() {
                let owner = path_line_index
                    .get(&(h.path.clone(), fp.clone()))
                    .or_else(|| {
                        rename_old_path
                            .and_then(|old| path_line_index.get(&(old.clone(), fp.clone())))
                    })
                    .or(corroborated_hunk_owner);

                if let Some(found) = owner {
                    match found {
                        LineOwner::Agent {
                            session_id,
                            checkpoint_ref,
                        } => {
                            classified.push(LineClass {
                                line: line.clone(),
                                fp,
                                actor: ActorKind::Agent,
                                session_id: Some(session_id.clone()),
                                checkpoint_ref: checkpoint_ref.clone(),
                                matched: true,
                            });
                            continue;
                        }
                        LineOwner::Ambiguous => {
                            classified.push(LineClass {
                                line: line.clone(),
                                fp,
                                actor: ActorKind::Unknown,
                                session_id: None,
                                checkpoint_ref: None,
                                matched: false,
                            });
                            continue;
                        }
                    }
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
        commit_sha: resolved_sha,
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
