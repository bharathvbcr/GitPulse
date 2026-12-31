// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shared local-first deterministic conflict service for Tauri, MCP, CLI, and
//! merge/restack/PR dry-run pipelines.
//!
//! Every resolution path operates strictly on local Git blobs and local DevMap
//! spans with zero network calls and zero LLM invocations, failing closed on
//! binary files, size limits (`MAX_PROPOSAL_FILE_BYTES`), missing stages, stale
//! DevMap hashes, overlapping edits, or remaining conflict markers.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::diff::conflict::{ConflictResolutionChoice, ConflictResolver};
use crate::diff::conflict_session::{
    self, ConflictFileChoice, ConflictSaveOutcome, ConflictSaveRequest, ProposalFileResolution,
    ProposalResolutionChoice,
};
use crate::engine::conflict_resolver::{
    resolve_conflict_file_with_reason, resolve_conflict_file_within, DevMapFallbackBudget,
    ResolutionTier,
};
use crate::engine::git_cli::{
    git_captured, git_captured_with_env, git_captured_with_stdin, git_text, validate_repo,
    without_lazy_fetch,
};
use crate::engine::git_writer::{BranchReplay, CommitSessionContext, GitWriter};
use crate::engine::land_proposals::{
    self, inspect_merge_conflicts_in_quarantine, inspect_merge_conflicts_in_quarantine_with_base,
    is_full_lowercase_oid, quarantine_alternates, read_blob_from_quarantine, ConflictFileKey,
    FileResolutionVerdict, LandAnswer, ProposedFileInput, MAX_PROPOSAL_FILE_BYTES,
};
use crate::engine::land_queue::{
    global_land_queue, ResolvedProposalLandOutcome, ResolvedProposalLandRequest,
};
use crate::engine::object_quarantine::ObjectQuarantine;
use crate::engine::process::DEFAULT_TIMEOUT;
use crate::harness::{GateArgv, HostCommand, HostRoute, PolicyVerdict};
use crate::ipc_error::CommandError;

// ---------------------------------------------------------------------------
// Working-tree deterministic auto-resolution (shared by Tauri, MCP, CLI)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoResolveFilePreview {
    pub file_path: String,
    pub revision: String,
    pub resolved: bool,
    pub tier: Option<ResolutionTier>,
    pub reason: Option<String>,
    pub resolved_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoResolveBatchFileInput {
    pub file_path: String,
    pub revision: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoResolveAllRequest {
    pub apply: bool,
    #[serde(default)]
    pub expected_revisions: Vec<AutoResolveBatchFileInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoResolveFileOutcome {
    pub file_path: String,
    pub revision: String,
    pub resolved: bool,
    pub applied: bool,
    pub staged: bool,
    pub tier: Option<ResolutionTier>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoResolveAllOutcome {
    pub apply: bool,
    pub total_conflicted: usize,
    pub resolved_count: usize,
    pub applied_count: usize,
    pub unresolved_count: usize,
    pub stopped_on_error: Option<String>,
    pub policy: Option<PolicyVerdict>,
    pub files: Vec<AutoResolveFileOutcome>,
}

#[derive(Default)]
struct VerdictFold(std::cell::RefCell<Option<PolicyVerdict>>);

impl VerdictFold {
    fn record(&self, verdict: PolicyVerdict) {
        use crate::harness::PolicyStatus::*;
        let rank = |v: &PolicyVerdict| match v.status {
            Blocked => 8,
            Warned => 7,
            Widened => 6,
            Granted => 5,
            Degraded => 4,
            Demoted => 3,
            Unchecked => 2,
            Allowed => 1,
        };
        let mut slot = self.0.borrow_mut();
        *slot = Some(match slot.take() {
            Some(previous) => {
                if rank(&previous) >= rank(&verdict) {
                    previous
                } else {
                    verdict
                }
            }
            None => verdict,
        });
    }

    fn finish(self) -> Option<PolicyVerdict> {
        self.0.into_inner()
    }
}

/// Saves a conflict resolution with every judged line, the target file's
/// included, folded into one verdict. Authorizes the literal target and the
/// exact object/index commands; the native transaction builds argv once for
/// judging and execution.
pub fn save_conflict_folded(
    repo_path: &str,
    request: &ConflictSaveRequest,
    judge_file: impl Fn(&str, &str) -> Result<PolicyVerdict, String>,
    judge_command: impl Fn(&GateArgv<'_>) -> Result<PolicyVerdict, String>,
) -> Result<(PolicyVerdict, ConflictSaveOutcome), CommandError> {
    let fold = VerdictFold::default();
    let output = conflict_session::save_with_gate(
        repo_path,
        request,
        |file, op| {
            fold.record(judge_file(file, op)?);
            Ok(())
        },
        |argv| {
            fold.record(judge_command(argv)?);
            Ok(())
        },
    )?;
    let policy = fold
        .finish()
        .ok_or("Conflict transaction did not produce a verdict")?;
    Ok((policy, output))
}

/// Evaluates deterministic Tier 1 / Tier 2 auto-resolution for one conflicted
/// working-tree file without mutating the working tree or index.
pub fn evaluate_auto_resolve_file(
    repo_path: &str,
    repo: &Path,
    file_path: &str,
) -> Result<(AutoResolveFilePreview, Option<String>), CommandError> {
    let snap = conflict_session::snapshot(repo_path, file_path)?;
    let (key, base_bytes, ours_bytes, theirs_bytes) =
        conflict_session::extract_stage_blobs(repo_path, &snap)?;
    let (res, reason) = resolve_conflict_file_with_reason(
        repo,
        &key,
        base_bytes.as_deref(),
        ours_bytes.as_deref(),
        theirs_bytes.as_deref(),
    );
    if res.verdict.is_resolved_by_rule() {
        if let Some(bytes) = res.verdict.resolved_bytes {
            if let Ok(text) = String::from_utf8(bytes) {
                return Ok((
                    AutoResolveFilePreview {
                        file_path: snap.file_path,
                        revision: snap.revision,
                        resolved: true,
                        tier: res.tier,
                        reason: None,
                        resolved_text: Some(text.clone()),
                    },
                    Some(text),
                ));
            }
        }
    }
    Ok((
        AutoResolveFilePreview {
            file_path: snap.file_path,
            revision: snap.revision,
            resolved: false,
            tier: None,
            reason: reason.or_else(|| {
                Some("Deterministic auto-resolution could not safely merge this file".into())
            }),
            resolved_text: None,
        },
        None,
    ))
}

/// Previews or applies deterministic Tier 1 / Tier 2 auto-resolution across all
/// conflicted files in a repository.
///
/// When `request.apply` is `true`, validates every eligible file's revision
/// token before writing and routes every file write and index stage through
/// [`save_conflict_folded`] so harness policy verdicts and revision checks apply
/// to every modified path.
pub fn auto_resolve_all_conflicts_with_gate(
    repo_path: &str,
    request: &AutoResolveAllRequest,
    judge_file: impl Fn(&str, &str) -> Result<PolicyVerdict, String>,
    judge_command: impl Fn(&GateArgv<'_>) -> Result<PolicyVerdict, String>,
) -> Result<AutoResolveAllOutcome, CommandError> {
    let repo = validate_repo(repo_path)?;
    let conflicted_paths = conflict_session::list_conflicted_paths(repo_path)?;

    let mut evaluated: Vec<(AutoResolveFilePreview, Option<String>)> =
        Vec::with_capacity(conflicted_paths.len());
    for path in &conflicted_paths {
        evaluated.push(evaluate_auto_resolve_file(repo_path, &repo, path)?);
    }

    if !request.apply {
        let mut resolved_count = 0usize;
        let mut unresolved_count = 0usize;
        let files = evaluated
            .into_iter()
            .map(|(preview, _)| {
                if preview.resolved {
                    resolved_count += 1;
                } else {
                    unresolved_count += 1;
                }
                AutoResolveFileOutcome {
                    file_path: preview.file_path,
                    revision: preview.revision,
                    resolved: preview.resolved,
                    applied: false,
                    staged: false,
                    tier: preview.tier,
                    reason: preview.reason,
                }
            })
            .collect();
        return Ok(AutoResolveAllOutcome {
            apply: false,
            total_conflicted: conflicted_paths.len(),
            resolved_count,
            applied_count: 0,
            unresolved_count,
            stopped_on_error: None,
            policy: None,
            files,
        });
    }

    // Apply mode: validate every eligible file's revision token before writing
    // any file so stale previews fail closed cleanly.
    let expected_by_path: HashMap<&str, &str> = request
        .expected_revisions
        .iter()
        .map(|entry| (entry.file_path.as_str(), entry.revision.as_str()))
        .collect();

    let mut revision_mismatch: Option<String> = None;
    for (preview, _) in &evaluated {
        if !preview.resolved {
            continue;
        }
        match expected_by_path.get(preview.file_path.as_str()) {
            Some(expected) if *expected == preview.revision => {}
            Some(_) => {
                revision_mismatch = Some(format!(
                    "Revision token changed for {} since preview; refresh before applying",
                    preview.file_path
                ));
                break;
            }
            None => {
                revision_mismatch = Some(format!(
                    "Missing preview revision token for {}; preview all conflicts before applying",
                    preview.file_path
                ));
                break;
            }
        }
    }

    if let Some(err_msg) = revision_mismatch {
        let mut resolved_count = 0usize;
        let mut unresolved_count = 0usize;
        let files = evaluated
            .into_iter()
            .map(|(preview, _)| {
                let reason = if preview.resolved {
                    resolved_count += 1;
                    match expected_by_path.get(preview.file_path.as_str()) {
                        Some(expected) if *expected == preview.revision => None,
                        Some(_) => Some("Revision changed since preview".into()),
                        None => Some("Missing expected revision token".into()),
                    }
                } else {
                    unresolved_count += 1;
                    preview.reason
                };
                AutoResolveFileOutcome {
                    file_path: preview.file_path,
                    revision: preview.revision,
                    resolved: preview.resolved,
                    applied: false,
                    staged: false,
                    tier: preview.tier,
                    reason,
                }
            })
            .collect();
        return Ok(AutoResolveAllOutcome {
            apply: true,
            total_conflicted: conflicted_paths.len(),
            resolved_count,
            applied_count: 0,
            unresolved_count,
            stopped_on_error: Some(err_msg),
            policy: None,
            files,
        });
    }

    let fold = VerdictFold::default();
    let mut resolved_count = 0usize;
    let mut applied_count = 0usize;
    let mut unresolved_count = 0usize;
    let mut stopped_on_error: Option<String> = None;
    let mut files = Vec::with_capacity(evaluated.len());

    for (preview, merged_opt) in evaluated {
        if !preview.resolved {
            unresolved_count += 1;
            files.push(AutoResolveFileOutcome {
                file_path: preview.file_path,
                revision: preview.revision,
                resolved: false,
                applied: false,
                staged: false,
                tier: None,
                reason: preview.reason,
            });
            continue;
        }
        resolved_count += 1;
        if stopped_on_error.is_some() {
            files.push(AutoResolveFileOutcome {
                file_path: preview.file_path,
                revision: preview.revision,
                resolved: true,
                applied: false,
                staged: false,
                tier: preview.tier,
                reason: Some("Skipped because an earlier file failed to apply".into()),
            });
            continue;
        }
        let Some(merged_text) = merged_opt else {
            stopped_on_error = Some(format!(
                "Missing synthesized text for {}",
                preview.file_path
            ));
            files.push(AutoResolveFileOutcome {
                file_path: preview.file_path,
                revision: preview.revision,
                resolved: true,
                applied: false,
                staged: false,
                tier: preview.tier,
                reason: Some("Missing synthesized text".into()),
            });
            continue;
        };

        let save_req = ConflictSaveRequest {
            file_path: preview.file_path.clone(),
            revision: preview.revision.clone(),
            choice: ConflictFileChoice::Content(merged_text),
        };
        match save_conflict_folded(repo_path, &save_req, &judge_file, &judge_command) {
            Ok((policy, output)) => {
                fold.record(policy);
                let staged = output.staged;
                let written = output.written;
                if staged {
                    applied_count += 1;
                } else {
                    stopped_on_error = Some(format!("{}: {}", preview.file_path, output.message));
                }
                files.push(AutoResolveFileOutcome {
                    file_path: preview.file_path,
                    revision: preview.revision,
                    resolved: true,
                    applied: written,
                    staged,
                    tier: preview.tier,
                    reason: (!staged).then_some(output.message),
                });
            }
            Err(err) => {
                let msg = err.into_message();
                stopped_on_error = Some(format!("{}: {msg}", preview.file_path));
                files.push(AutoResolveFileOutcome {
                    file_path: preview.file_path,
                    revision: preview.revision,
                    resolved: true,
                    applied: false,
                    staged: false,
                    tier: preview.tier,
                    reason: Some(msg),
                });
            }
        }
    }

    Ok(AutoResolveAllOutcome {
        apply: true,
        total_conflicted: conflicted_paths.len(),
        resolved_count,
        applied_count,
        unresolved_count,
        stopped_on_error,
        policy: fold.finish(),
        files,
    })
}

// ---------------------------------------------------------------------------
// ODB deterministic conflict resolution (single-branch merge, restack, PR dry-run)
// ---------------------------------------------------------------------------

/// Outcome of deterministically resolving an ODB merge conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OdbAutoResolveOutcome {
    pub tree_oid: String,
    pub tiers: Vec<ResolutionTier>,
    pub resolved_files: Vec<String>,
}

/// Validates that resolved bytes are UTF-8 (or non-marker-bearing), within
/// `MAX_PROPOSAL_FILE_BYTES`, and free of Git conflict markers.
fn validate_resolved_file_bytes(path: &str, mode: &str, bytes: &[u8]) -> Result<(), CommandError> {
    if bytes.len() > MAX_PROPOSAL_FILE_BYTES {
        return Err(format!(
            "Resolved file {path} exceeds the {MAX_PROPOSAL_FILE_BYTES}-byte limit"
        )
        .into());
    }
    if !matches!(mode, "100644" | "100755") {
        return Err(format!("Unsupported resolved file mode {mode:?} for {path}").into());
    }
    if bytes.contains(&0) {
        return Err(format!("Resolved file {path} contains NUL bytes").into());
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| format!("Resolved file {path} is not valid UTF-8"))?;
    ConflictResolver::validate_marker_free(text, 7)
        .map_err(|e| CommandError::plain(format!("{path}: {e}")))?;
    Ok(())
}

/// Deduplicates resolution tiers while preserving deterministic order of first
/// appearance.
fn dedup_tiers(tiers: Vec<ResolutionTier>) -> Vec<ResolutionTier> {
    let mut out = Vec::with_capacity(tiers.len());
    for tier in tiers {
        if !out.contains(&tier) {
            out.push(tier);
        }
    }
    out
}

/// Convenience wrapper around [`inspect_auto_resolve_in_quarantine`] that
/// opens a fresh read-only [`ObjectQuarantine`] for callers without an
/// existing quarantine handle.
pub fn inspect_auto_resolve_fresh_quarantine(
    repo: &Path,
    ours_commit: &str,
    theirs_commit: &str,
    _merge_base_override: Option<&str>,
    budget: &mut DevMapFallbackBudget,
) -> Result<Option<Vec<ResolutionTier>>, CommandError> {
    let quarantine = ObjectQuarantine::new(repo).map_err(|e| CommandError::plain(e.to_string()))?;
    let alternates = quarantine_alternates(repo)?;
    Ok(inspect_auto_resolve_in_quarantine(
        repo,
        &quarantine,
        &alternates,
        ours_commit,
        theirs_commit,
        budget,
    ))
}

/// Inspects a conflicted merge `(ours_commit, theirs_commit)` inside an
/// existing [`ObjectQuarantine`] (strictly read-only against the main repo) and
/// checks whether every conflicted file resolves deterministically under
/// `budget`.
///
/// Returns `Some(tiers)` only when every conflicted file resolves cleanly with
/// valid marker-free bytes and `!conflict_without_file`; returns `None`
/// (fail-closed) otherwise.
pub fn inspect_auto_resolve_in_quarantine(
    repo: &Path,
    quarantine: &ObjectQuarantine,
    alternates: &OsStr,
    ours_commit: &str,
    theirs_commit: &str,
    budget: &mut DevMapFallbackBudget,
) -> Option<Vec<ResolutionTier>> {
    let inspection = inspect_merge_conflicts_in_quarantine(
        repo,
        quarantine,
        alternates,
        ours_commit,
        theirs_commit,
    )
    .ok()?;
    if inspection.clean {
        return Some(Vec::new());
    }
    if inspection.conflict_without_file || inspection.conflicts.is_empty() {
        return None;
    }

    let mut tiers = Vec::with_capacity(inspection.conflicts.len());
    for conflict in &inspection.conflicts {
        let base_bytes =
            read_blob_from_quarantine(repo, quarantine, alternates, &conflict.key.base_oid)
                .ok()
                .flatten();
        let ours_bytes =
            read_blob_from_quarantine(repo, quarantine, alternates, &conflict.key.ours_oid)
                .ok()
                .flatten();
        let theirs_bytes =
            read_blob_from_quarantine(repo, quarantine, alternates, &conflict.key.theirs_oid)
                .ok()
                .flatten();

        let outcome = resolve_conflict_file_within(
            repo,
            &conflict.key,
            base_bytes.as_deref(),
            ours_bytes.as_deref(),
            theirs_bytes.as_deref(),
            budget,
        );
        if !outcome.verdict.is_resolved_by_rule() {
            return None;
        }
        let mode = outcome.verdict.resolved_mode.as_deref().unwrap_or("100644");
        let bytes = outcome.verdict.resolved_bytes.as_deref()?;
        if validate_resolved_file_bytes(&conflict.key.path, mode, bytes).is_err() {
            return None;
        }
        if let Some(tier) = outcome.tier {
            tiers.push(tier);
        }
    }

    Some(dedup_tiers(tiers))
}

/// Evaluates deterministic resolution for a conflicted merge in a temporary
/// [`ObjectQuarantine`]. Returns `Some((resolved_files, tiers))` only when
/// every conflicted file resolves cleanly and `!conflict_without_file`.
fn resolve_conflicts_in_fresh_quarantine(
    repo: &Path,
    ours_commit: &str,
    theirs_commit: &str,
    merge_base_override: Option<&str>,
    budget: &mut DevMapFallbackBudget,
) -> Result<Option<(Vec<ProposedFileInput>, Vec<ResolutionTier>)>, CommandError> {
    let quarantine = ObjectQuarantine::new(repo).map_err(|e| CommandError::plain(e.to_string()))?;
    let alternates = quarantine_alternates(repo)?;
    let inspection = inspect_merge_conflicts_in_quarantine_with_base(
        repo,
        &quarantine,
        &alternates,
        merge_base_override,
        ours_commit,
        theirs_commit,
    )?;

    if inspection.clean {
        return Ok(Some((Vec::new(), Vec::new())));
    }
    if inspection.conflict_without_file || inspection.conflicts.is_empty() {
        return Ok(None);
    }

    let mut resolved_inputs = Vec::with_capacity(inspection.conflicts.len());
    let mut tiers = Vec::with_capacity(inspection.conflicts.len());

    for conflict in &inspection.conflicts {
        let base_bytes =
            read_blob_from_quarantine(repo, &quarantine, &alternates, &conflict.key.base_oid)
                .ok()
                .flatten();
        let ours_bytes =
            read_blob_from_quarantine(repo, &quarantine, &alternates, &conflict.key.ours_oid)
                .ok()
                .flatten();
        let theirs_bytes =
            read_blob_from_quarantine(repo, &quarantine, &alternates, &conflict.key.theirs_oid)
                .ok()
                .flatten();

        let outcome = resolve_conflict_file_within(
            repo,
            &conflict.key,
            base_bytes.as_deref(),
            ours_bytes.as_deref(),
            theirs_bytes.as_deref(),
            budget,
        );
        if !outcome.verdict.is_resolved_by_rule() {
            return Ok(None);
        }
        let mode = outcome
            .verdict
            .resolved_mode
            .clone()
            .filter(|m| matches!(m.as_str(), "100644" | "100755"))
            .unwrap_or_else(|| "100644".to_string());
        let Some(bytes) = outcome.verdict.resolved_bytes else {
            return Ok(None);
        };
        if validate_resolved_file_bytes(&conflict.key.path, &mode, &bytes).is_err() {
            return Ok(None);
        }
        if let Some(tier) = outcome.tier {
            tiers.push(tier);
        }
        resolved_inputs.push(ProposedFileInput {
            path: conflict.key.path.clone(),
            mode,
            bytes,
        });
    }

    Ok(Some((resolved_inputs, dedup_tiers(tiers))))
}

/// Patches `base_merged_tree_oid` in the repository's own ODB with
/// `resolved_files`, gating every `hash-object` and `mktree` call through
/// `gate`. Never touches `.git/index` or the working tree.
fn materialize_resolved_tree_in_odb(
    repo: &Path,
    base_merged_tree_oid: &str,
    resolved_files: &[ProposedFileInput],
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<String, CommandError> {
    if !is_full_lowercase_oid(base_merged_tree_oid) {
        return Err(format!("Invalid base merged tree OID: {base_merged_tree_oid:?}").into());
    }
    if resolved_files.is_empty() {
        return Ok(base_merged_tree_oid.to_string());
    }

    #[derive(Default)]
    struct TreePatch {
        files: BTreeMap<String, (String, String)>,
        dirs: BTreeMap<String, TreePatch>,
    }

    fn insert_patch(
        node: &mut TreePatch,
        segments: &[&str],
        mode: String,
        blob_oid: String,
        full_path: &str,
    ) -> Result<(), CommandError> {
        let Some((head, tail)) = segments.split_first() else {
            return Err(format!("Empty path segments for {full_path:?}").into());
        };
        if tail.is_empty() {
            if node.dirs.contains_key(*head) || node.files.contains_key(*head) {
                return Err(format!("Duplicate or colliding resolved path: {full_path:?}").into());
            }
            node.files.insert((*head).to_string(), (mode, blob_oid));
            Ok(())
        } else {
            if node.files.contains_key(*head) {
                return Err(format!("File/directory collision at {full_path:?}").into());
            }
            let child = node.dirs.entry((*head).to_string()).or_default();
            insert_patch(child, tail, mode, blob_oid, full_path)
        }
    }

    let mut root = TreePatch::default();
    for file in resolved_files {
        validate_resolved_file_bytes(&file.path, &file.mode, &file.bytes)?;
        let hash_cmd = HostCommand::git(["hash-object", "-w", "--stdin"]);
        gate(&hash_cmd.line())?;
        let run = git_captured_with_stdin(repo, &["hash-object", "-w", "--stdin"], &file.bytes)?
            .require_complete("git hash-object")?;
        if !run.success {
            return Err(format!(
                "git hash-object failed for {}: {}",
                file.path,
                String::from_utf8_lossy(&run.stderr).trim()
            )
            .into());
        }
        let blob_oid = String::from_utf8_lossy(&run.stdout).trim().to_string();
        if !is_full_lowercase_oid(&blob_oid) {
            return Err(format!("git hash-object returned invalid OID {blob_oid:?}").into());
        }
        let segments: Vec<&str> = file.path.split('/').filter(|s| !s.is_empty()).collect();
        insert_patch(
            &mut root,
            &segments,
            file.mode.clone(),
            blob_oid,
            &file.path,
        )?;
    }

    fn patch_tree(
        repo: &Path,
        existing_tree_oid: Option<&str>,
        patch: &TreePatch,
        gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    ) -> Result<String, CommandError> {
        let mut entries: BTreeMap<String, (String, String, String)> = BTreeMap::new();
        if let Some(tree_oid) = existing_tree_oid {
            let run = without_lazy_fetch(|| git_captured(repo, &["ls-tree", "-z", tree_oid]))?
                .require_complete("git ls-tree")?;
            if !run.success {
                return Err(format!(
                    "git ls-tree failed for {tree_oid}: {}",
                    String::from_utf8_lossy(&run.stderr).trim()
                )
                .into());
            }
            for record in run.stdout.split(|&b| b == 0) {
                if record.is_empty() {
                    continue;
                }
                let Some(tab) = record.iter().position(|&b| b == b'\t') else {
                    return Err("Malformed git ls-tree record".into());
                };
                let header = std::str::from_utf8(&record[..tab])
                    .map_err(|e| format!("Invalid UTF-8 in ls-tree header: {e}"))?;
                let name = std::str::from_utf8(&record[tab + 1..])
                    .map_err(|e| format!("Invalid UTF-8 in ls-tree name: {e}"))?;
                let mut parts = header.split(' ');
                let mode = parts.next().unwrap_or_default().to_string();
                let obj_type = parts.next().unwrap_or_default().to_string();
                let oid = parts.next().unwrap_or_default().to_string();
                entries.insert(name.to_string(), (mode, obj_type, oid));
            }
        }

        for (name, (mode, blob_oid)) in &patch.files {
            entries.insert(
                name.clone(),
                (mode.clone(), "blob".to_string(), blob_oid.clone()),
            );
        }

        for (dir_name, child_patch) in &patch.dirs {
            let existing_child_oid = entries
                .get(dir_name)
                .filter(|(_, obj_type, _)| obj_type == "tree")
                .map(|(_, _, oid)| oid.as_str());
            let new_child_oid = patch_tree(repo, existing_child_oid, child_patch, gate)?;
            entries.insert(
                dir_name.clone(),
                ("040000".to_string(), "tree".to_string(), new_child_oid),
            );
        }

        let mut mktree_input = Vec::new();
        for (name, (mode, obj_type, oid)) in entries {
            mktree_input.extend_from_slice(format!("{mode} {obj_type} {oid}\t{name}\0").as_bytes());
        }
        let mktree_cmd = HostCommand::git(["mktree", "-z"]);
        gate(&mktree_cmd.line())?;
        let run = git_captured_with_stdin(repo, &["mktree", "-z"], &mktree_input)?
            .require_complete("git mktree")?;
        if !run.success {
            return Err(format!(
                "git mktree failed: {}",
                String::from_utf8_lossy(&run.stderr).trim()
            )
            .into());
        }
        let new_tree = String::from_utf8_lossy(&run.stdout).trim().to_string();
        if !is_full_lowercase_oid(&new_tree) {
            return Err(format!("git mktree returned invalid tree OID {new_tree:?}").into());
        }
        Ok(new_tree)
    }

    patch_tree(repo, Some(base_merged_tree_oid), &root, gate)
}

/// Attempts deterministic Tier 1 / Tier 2 conflict resolution for an already
/// conflicted ODB merge tree (`base_merged_tree_oid`), bounded by `budget`.
///
/// Returns `Ok(Some(OdbAutoResolveOutcome))` only when every conflicted file
/// resolves deterministically and the patched tree materializes cleanly in the
/// repository ODB. Fails closed (`Ok(None)`) on any unresolved conflict.
pub fn try_auto_resolve_odb_merge(
    repo: &Path,
    ours_commit: &str,
    theirs_commit: &str,
    merge_base_override: Option<&str>,
    base_merged_tree_oid: &str,
    budget: &mut DevMapFallbackBudget,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<Option<OdbAutoResolveOutcome>, CommandError> {
    let Some((resolved_inputs, tiers)) = resolve_conflicts_in_fresh_quarantine(
        repo,
        ours_commit,
        theirs_commit,
        merge_base_override,
        budget,
    )?
    else {
        return Ok(None);
    };

    if resolved_inputs.is_empty() {
        return Ok(Some(OdbAutoResolveOutcome {
            tree_oid: base_merged_tree_oid.to_string(),
            tiers,
            resolved_files: Vec::new(),
        }));
    }

    let resolved_files = resolved_inputs.iter().map(|f| f.path.clone()).collect();
    let tree_oid =
        materialize_resolved_tree_in_odb(repo, base_merged_tree_oid, &resolved_inputs, gate)?;
    Ok(Some(OdbAutoResolveOutcome {
        tree_oid,
        tiers,
        resolved_files,
    }))
}

/// Deterministic commit-by-commit ODB replay fallback for stack restack when
/// `git replay` reports a conflict.
///
/// Walks `base_oid..old_tip` in chronological first-parent order, replaying
/// each commit onto `onto_oid` via `git merge-tree --merge-base=<commit^>` and
/// invoking `resolve_conflict_file_within` under `budget` whenever a commit
/// conflicts. Fails closed (`Ok(BranchReplay::Conflict)`) if any commit is a
/// merge/root commit or has any file that cannot be deterministically resolved.
pub fn try_deterministic_replay_branch(
    repo: &Path,
    onto_oid: &str,
    base_oid: &str,
    old_tip: &str,
    budget: &mut DevMapFallbackBudget,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<BranchReplay, CommandError> {
    if !is_full_lowercase_oid(onto_oid)
        || !is_full_lowercase_oid(base_oid)
        || !is_full_lowercase_oid(old_tip)
    {
        return Ok(BranchReplay::Conflict);
    }

    GitWriter::refuse_fixture_identity(repo, false)?;
    let range = format!("{base_oid}..{old_tip}");
    let rev_list = git_text(repo, &["rev-list", "--reverse", "--first-parent", &range])?;
    let commits: Vec<&str> = rev_list
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if commits.is_empty() {
        return Ok(BranchReplay::Conflict);
    }

    let mut current_onto = onto_oid.to_string();

    for commit in commits {
        let parents_line = git_text(repo, &["rev-list", "--parents", "-n", "1", commit])?;
        let parts: Vec<&str> = parents_line.split_whitespace().collect();
        // Fail closed on root commits (1 token) or merge commits (>2 tokens).
        if parts.len() != 2 {
            return Ok(BranchReplay::Conflict);
        }
        let parent_oid = parts[1];

        let Some((resolved_inputs, _tiers)) = resolve_conflicts_in_fresh_quarantine(
            repo,
            &current_onto,
            commit,
            Some(parent_oid),
            budget,
        )?
        else {
            return Ok(BranchReplay::Conflict);
        };

        // Now that the step is proven clean or deterministically resolvable,
        // run `git merge-tree --write-tree` in the repository ODB (gated) and
        // patch any conflicted files.
        let mt_cmd = HostCommand::git(["merge-tree", "--write-tree", "--no-messages"])
            .word("--merge-base")
            .oid(parent_oid)
            .oid(&current_onto)
            .oid(commit);
        gate(&mt_cmd.line())?;
        let mt_run = git_captured(
            repo,
            &[
                "merge-tree",
                "--write-tree",
                "--no-messages",
                "--merge-base",
                parent_oid,
                &current_onto,
                commit,
            ],
        )?
        .require_complete("git merge-tree")?;
        if !matches!(mt_run.status_code, 0 | 1) {
            return Ok(BranchReplay::Conflict);
        }
        let base_merged_tree = String::from_utf8_lossy(&mt_run.stdout)
            .lines()
            .next()
            .unwrap_or_default()
            .trim()
            .to_string();
        if !is_full_lowercase_oid(&base_merged_tree) {
            return Ok(BranchReplay::Conflict);
        }

        let final_tree = if resolved_inputs.is_empty() {
            base_merged_tree
        } else {
            materialize_resolved_tree_in_odb(repo, &base_merged_tree, &resolved_inputs, gate)?
        };

        // Preserve original commit author metadata and commit message.
        let meta_run = git_captured(
            repo,
            &["show", "-s", "--format=%an%x00%ae%x00%aI%x00%B", commit],
        )?
        .require_complete("git show")?;
        if !meta_run.success {
            return Err(format!(
                "failed to read commit metadata for {commit}: {}",
                String::from_utf8_lossy(&meta_run.stderr).trim()
            )
            .into());
        }
        let mut meta_fields = meta_run.stdout.splitn(4, |&b| b == 0);
        let author_name = std::str::from_utf8(meta_fields.next().unwrap_or_default())
            .unwrap_or_default()
            .to_string();
        let author_email = std::str::from_utf8(meta_fields.next().unwrap_or_default())
            .unwrap_or_default()
            .to_string();
        let author_date = std::str::from_utf8(meta_fields.next().unwrap_or_default())
            .unwrap_or_default()
            .to_string();
        let message = std::str::from_utf8(meta_fields.next().unwrap_or_default())
            .unwrap_or_default()
            .to_string();

        let ct_cmd = HostCommand::git(["commit-tree"])
            .oid(&final_tree)
            .word("-p")
            .oid(&current_onto);
        gate(&ct_cmd.line())?;

        let env_pairs: [(&str, &str); 3] = [
            ("GIT_AUTHOR_NAME", author_name.as_str()),
            ("GIT_AUTHOR_EMAIL", author_email.as_str()),
            ("GIT_AUTHOR_DATE", author_date.as_str()),
        ];
        let ct_run = git_captured_with_env(
            repo,
            &[
                "commit-tree",
                &final_tree,
                "-p",
                &current_onto,
                "-m",
                &message,
            ],
            DEFAULT_TIMEOUT,
            &env_pairs,
        )?
        .require_complete("git commit-tree")?;
        if !ct_run.success {
            return Err(format!(
                "git commit-tree failed during deterministic replay: {}",
                String::from_utf8_lossy(&ct_run.stderr).trim()
            )
            .into());
        }
        let new_commit_oid = String::from_utf8_lossy(&ct_run.stdout).trim().to_string();
        if !is_full_lowercase_oid(&new_commit_oid) {
            return Err(
                format!("git commit-tree returned invalid commit OID {new_commit_oid:?}").into(),
            );
        }
        current_onto = new_commit_oid;
    }

    Ok(BranchReplay::NewTip(current_onto))
}

// ---------------------------------------------------------------------------
// Shared proposal resolution parsing & landing (MCP + CLI parity)
// ---------------------------------------------------------------------------

/// Wire-level chunk resolution entry accepted by headless MCP and CLI callers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalChunkChoiceSpec {
    pub kind: String,
    #[serde(default)]
    pub custom: Option<String>,
}

impl ProposalChunkChoiceSpec {
    pub fn to_engine_choice(&self) -> Result<ConflictResolutionChoice, String> {
        match self.kind.trim() {
            "unresolved" => Ok(ConflictResolutionChoice::Unresolved),
            "accept_ours" => Ok(ConflictResolutionChoice::AcceptOurs),
            "accept_theirs" => Ok(ConflictResolutionChoice::AcceptTheirs),
            "accept_both_ours_first" => Ok(ConflictResolutionChoice::AcceptBothOursFirst),
            "accept_both_theirs_first" => Ok(ConflictResolutionChoice::AcceptBothTheirsFirst),
            "custom" => {
                let text = self.custom.clone().ok_or_else(|| {
                    "chunk choice 'custom' requires a non-null 'custom' text field".to_string()
                })?;
                Ok(ConflictResolutionChoice::Custom(text))
            }
            other => Err(format!(
                "unsupported chunk resolution kind {other:?} (expected accept_ours, accept_theirs, accept_both_ours_first, accept_both_theirs_first, custom, or unresolved)"
            )),
        }
    }
}

/// Wire-level per-file proposal resolution entry accepted by headless MCP and
/// CLI callers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalFileResolutionSpec {
    pub file_path: String,
    pub choice: String,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub chunks: Option<Vec<ProposalChunkChoiceSpec>>,
    #[serde(default)]
    pub hold_reason: Option<String>,
}

impl ProposalFileResolutionSpec {
    pub fn to_proposal_resolution(&self) -> Result<ProposalFileResolution, String> {
        let choice = match self.choice.as_str() {
            "accept_proposal" => ProposalResolutionChoice::AcceptProposal,
            "ours" => ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Ours),
            "theirs" => ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Theirs),
            "content" => {
                let text = self.content.clone().ok_or_else(|| {
                    format!(
                        "resolution choice 'content' for {} requires a 'content' string",
                        self.file_path
                    )
                })?;
                if text.len() > MAX_PROPOSAL_FILE_BYTES {
                    return Err(format!(
                        "resolution content for {} exceeds the {MAX_PROPOSAL_FILE_BYTES}-byte limit",
                        self.file_path
                    ));
                }
                ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Content(text))
            }
            "chunks" => {
                let raw_chunks = self.chunks.as_ref().ok_or_else(|| {
                    format!(
                        "resolution choice 'chunks' for {} requires a 'chunks' array",
                        self.file_path
                    )
                })?;
                if raw_chunks.is_empty() {
                    return Err(format!(
                        "resolution choice 'chunks' for {} requires at least one chunk choice",
                        self.file_path
                    ));
                }
                let mut parsed = Vec::with_capacity(raw_chunks.len());
                for chunk in raw_chunks {
                    parsed.push(chunk.to_engine_choice()?);
                }
                ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Chunks(parsed))
            }
            other => {
                return Err(format!(
                    "unsupported proposal resolution choice {other:?} (expected accept_proposal, ours, theirs, content, or chunks)"
                ));
            }
        };

        Ok(ProposalFileResolution {
            file_path: self.file_path.clone(),
            revision: self.revision.clone(),
            choice,
        })
    }
}

/// Request to land a parked proposal via the shared headless service (used by
/// MCP `waylode_land_proposals` and CLI `proposals land`).
pub struct HeadlessProposalLandRequest {
    pub repo_path: String,
    pub proposal_ref: String,
    pub target_branch: String,
    pub expected_proposal_commit_oid: Option<String>,
    pub expected_target_tip_oid: Option<String>,
    pub tree_oid: Option<String>,
    pub resolutions: Vec<ProposalFileResolutionSpec>,
    pub held: bool,
    pub resolver: Option<String>,
    pub default_resolver: &'static str,
    pub requested_by: Option<String>,
    pub default_requested_by: &'static str,
    pub commit_message: Option<String>,
    pub session: Option<CommitSessionContext>,
    pub resolver_session: Option<CommitSessionContext>,
}

/// Verifies and lands a parked conflict proposal via CAS under an unmarked
/// (CLI / agent) host route, preserving `session` and `resolver_session`
/// provenance and supporting `accept_proposal`, `ours`, `theirs`, `content`,
/// and `chunks`.
pub fn land_proposal_headless(
    req: HeadlessProposalLandRequest,
) -> Result<ResolvedProposalLandOutcome, crate::engine::land_queue::LandError> {
    land_proposal_headless_with_route(req, HostRoute::Unmarked)
}

/// Verifies and lands a parked conflict proposal via CAS under an explicit
/// `HostRoute` (e.g. `HostRoute::tool(McpTool::LandProposals, false)`).
pub(crate) fn land_proposal_headless_with_route(
    req: HeadlessProposalLandRequest,
    route: HostRoute,
) -> Result<ResolvedProposalLandOutcome, crate::engine::land_queue::LandError> {
    use crate::engine::land_queue::LandError;

    let repo = validate_repo(&req.repo_path).map_err(|e| LandError::Failed {
        message: e.into_message(),
    })?;
    let pkg = land_proposals::read_proposal_by_ref(&repo, &req.proposal_ref)
        .map_err(|e| LandError::Failed {
            message: e.into_message(),
        })?
        .ok_or_else(|| LandError::Failed {
            message: format!("proposal ref {} does not exist", req.proposal_ref),
        })?;

    if req.resolutions.is_empty() {
        return Err(LandError::Failed {
            message: "action 'land' requires per-file resolutions; tree_oid only checks the tree they build".to_string(),
        });
    }

    let mut parsed_resolutions = Vec::with_capacity(req.resolutions.len());
    let mut choice_by_path: HashMap<String, (&str, Option<String>)> =
        HashMap::with_capacity(req.resolutions.len());
    for item in &req.resolutions {
        let parsed = item
            .to_proposal_resolution()
            .map_err(|message| LandError::Failed { message })?;
        choice_by_path.insert(
            item.file_path.clone(),
            (item.choice.as_str(), item.hold_reason.clone()),
        );
        parsed_resolutions.push(parsed);
    }

    let built = conflict_session::build_proposal_tree_for_landing(
        &req.repo_path,
        &conflict_session::BuildProposalTreeRequest {
            proposal_ref: req.proposal_ref.clone(),
            expected_proposal_commit_oid: req.expected_proposal_commit_oid.clone(),
            target_tip_oid: req.expected_target_tip_oid.clone(),
            resolutions: parsed_resolutions,
        },
        req.tree_oid.as_deref(),
    )
    .map_err(|e| LandError::Failed {
        message: e.into_message(),
    })?;

    let mut verdicts: Vec<FileResolutionVerdict> = built
        .keys
        .into_iter()
        .map(|key| {
            let entry = choice_by_path.get(&key.path);
            let hold = entry
                .and_then(|(_, h)| h.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(reason) = hold {
                FileResolutionVerdict::held(
                    key,
                    land_proposals::ResolutionOrigin::Model,
                    reason.to_string(),
                )
            } else if req.held {
                FileResolutionVerdict::held(
                    key,
                    land_proposals::ResolutionOrigin::Model,
                    "held for manual review",
                )
            } else if matches!(
                entry.map(|(c, _)| *c),
                Some("ours" | "theirs" | "content" | "chunks")
            ) {
                FileResolutionVerdict::resolved_by_rule(key, None, None)
            } else {
                FileResolutionVerdict::proposed_by_model(key, None, None)
            }
        })
        .collect();

    if verdicts.is_empty() {
        let dummy_key = ConflictFileKey::new(
            "proposal",
            "0".repeat(40),
            "0".repeat(40),
            "0".repeat(40),
            "100644",
            "100644",
            "100644",
        );
        let v = if req.held {
            FileResolutionVerdict::held(
                dummy_key,
                land_proposals::ResolutionOrigin::Model,
                "held for manual review",
            )
        } else {
            FileResolutionVerdict::proposed_by_model(dummy_key, None, None)
        };
        verdicts.push(v);
    }

    let resolver = req
        .resolver
        .filter(|s| !s.trim().is_empty())
        .or_else(|| (!pkg.summary.resolver.trim().is_empty()).then(|| pkg.summary.resolver.clone()))
        .unwrap_or_else(|| req.default_resolver.to_string());
    let requested_by = req
        .requested_by
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            (!pkg.summary.requested_by.trim().is_empty()).then(|| pkg.summary.requested_by.clone())
        })
        .unwrap_or_else(|| req.default_requested_by.to_string());

    global_land_queue().land_resolved_proposal(ResolvedProposalLandRequest {
        repo,
        proposal_ref: req.proposal_ref,
        target_branch: req.target_branch,
        expected_proposal_commit_oid: req.expected_proposal_commit_oid,
        expected_target_tip_oid: built.target_tip_oid,
        tree_oid: built.tree_oid,
        answer: LandAnswer { files: verdicts },
        resolver,
        requested_by,
        commit_message: req.commit_message,
        session: req.session,
        resolver_session: req.resolver_session,
        route,
        cancel: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_cli::git_captured;
    use crate::engine::merge_tree::{self, IntegrateFailure, MergeRequest};
    use crate::engine::stack_restack;
    use crate::harness::{PolicyStatus, PolicyVerdict};
    use std::path::PathBuf;
    use std::process::Command;

    fn allow_verdict() -> PolicyVerdict {
        PolicyVerdict {
            status: PolicyStatus::Allowed,
            checked: true,
            target: "test".into(),
            rule: String::new(),
            severity: String::new(),
            reason: String::new(),
            demoted: String::new(),
            grant_id: String::new(),
            granted_by: String::new(),
            widened: String::new(),
            degraded: Vec::new(),
            task_id: String::new(),
            detail: String::new(),
            detail_code: String::new(),
        }
    }

    fn git(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .expect("git spawn");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn make_temp_repo(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "waylode-conflict-svc-{prefix}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["config", "user.name", "Test"]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "core.hooksPath", ".git/hooks"]);
        git(&dir, &["config", "waylode.provenanceTrailers", "true"]);
        dir
    }

    /// Creates a repo with `main` and `feat` having a disjoint Rust import
    /// conflict in `src/lib.rs` (Tier 1 auto-resolvable) and optionally an
    /// overlapping edit in `src/overlap.rs` (fail-closed).
    fn setup_conflict_branches(prefix: &str, include_overlap: bool) -> (PathBuf, String, String) {
        let dir = make_temp_repo(prefix);
        std::fs::create_dir_all(dir.join(".waylode")).unwrap();
        std::fs::write(
            dir.join(".waylode/ci.toml"),
            "replace_auto = true\n\n[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("src/lib.rs"),
            "use std::fmt;\n\npub fn run() -> usize {\n    1\n}\n",
        )
        .unwrap();
        if include_overlap {
            std::fs::write(dir.join("src/overlap.rs"), "pub const X: i32 = 1;\n").unwrap();
        }
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "base"]);

        git(&dir, &["checkout", "-q", "-b", "feat"]);
        std::fs::write(
            dir.join("src/lib.rs"),
            "use std::fmt;\nuse std::collections::HashMap;\n\npub fn run() -> usize {\n    1\n}\n",
        )
        .unwrap();
        if include_overlap {
            std::fs::write(dir.join("src/overlap.rs"), "pub const X: i32 = 2;\n").unwrap();
        }
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "feat change"]);
        let feat_oid = git(&dir, &["rev-parse", "HEAD"]);

        git(&dir, &["checkout", "-q", "main"]);
        std::fs::write(
            dir.join("src/lib.rs"),
            "use std::fmt;\nuse std::io;\n\npub fn run() -> usize {\n    1\n}\n",
        )
        .unwrap();
        if include_overlap {
            std::fs::write(dir.join("src/overlap.rs"), "pub const X: i32 = 3;\n").unwrap();
        }
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "main change"]);
        let main_oid = git(&dir, &["rev-parse", "HEAD"]);

        (dir, main_oid, feat_oid)
    }

    #[test]
    fn working_tree_preview_apply_and_stale_revision_fail_closed() {
        let (dir, _, _) = setup_conflict_branches("wt", true);
        let repo_str = dir.to_string_lossy().to_string();

        // Trigger a working-tree merge conflict with 1 Tier-1 file + 1 overlapping file.
        let status = Command::new("git")
            .current_dir(&dir)
            .args(["merge", "--no-commit", "feat"])
            .output()
            .unwrap();
        assert!(!status.status.success(), "expected merge conflict");

        // 1. Preview mode must not modify working tree or index.
        let preview = auto_resolve_all_conflicts_with_gate(
            &repo_str,
            &AutoResolveAllRequest {
                apply: false,
                expected_revisions: Vec::new(),
            },
            |_, _| Ok(allow_verdict()),
            |_| Ok(allow_verdict()),
        )
        .expect("preview succeeds");
        assert!(!preview.apply);
        assert_eq!(preview.total_conflicted, 2);
        assert_eq!(preview.resolved_count, 1);
        assert_eq!(preview.applied_count, 0);
        assert_eq!(preview.unresolved_count, 1);
        let lib_entry = preview
            .files
            .iter()
            .find(|f| f.file_path == "src/lib.rs")
            .expect("src/lib.rs preview");
        assert!(lib_entry.resolved);
        assert_eq!(lib_entry.tier, Some(ResolutionTier::Tier1Imports));
        let overlap_entry = preview
            .files
            .iter()
            .find(|f| f.file_path == "src/overlap.rs")
            .expect("src/overlap.rs preview");
        assert!(!overlap_entry.resolved);

        // 2. Apply with stale revision fails closed without writing or staging.
        let stale = auto_resolve_all_conflicts_with_gate(
            &repo_str,
            &AutoResolveAllRequest {
                apply: true,
                expected_revisions: vec![AutoResolveBatchFileInput {
                    file_path: "src/lib.rs".into(),
                    revision: "0000000000000000".into(),
                }],
            },
            |_, _| Ok(allow_verdict()),
            |_| Ok(allow_verdict()),
        )
        .expect("stale revision returns structured fail-closed outcome");
        assert!(
            stale.stopped_on_error.is_some(),
            "stale revision must report stopped_on_error"
        );
        assert_eq!(
            stale.applied_count, 0,
            "stale revision must not apply any files"
        );

        // 3. Apply with matching revision stages src/lib.rs cleanly and leaves overlap unresolved.
        let applied = auto_resolve_all_conflicts_with_gate(
            &repo_str,
            &AutoResolveAllRequest {
                apply: true,
                expected_revisions: vec![AutoResolveBatchFileInput {
                    file_path: "src/lib.rs".into(),
                    revision: lib_entry.revision.clone(),
                }],
            },
            |_, _| Ok(allow_verdict()),
            |_| Ok(allow_verdict()),
        )
        .expect("apply succeeds");
        assert!(applied.apply);
        assert_eq!(applied.applied_count, 1);
        assert_eq!(applied.unresolved_count, 1);
        assert!(applied.stopped_on_error.is_none());
        let merged = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        assert!(merged.contains("use std::collections::HashMap;"));
        assert!(merged.contains("use std::io;"));
        assert!(!merged.contains("<<<<<<<"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn single_branch_merge_auto_resolves_imports_and_fails_closed_on_overlap() {
        // Happy path: disjoint import conflict resolves deterministically via merge_tree::prepare.
        let (dir_ok, _, _) = setup_conflict_branches("merge-ok", false);
        let prepared = merge_tree::prepare(
            MergeRequest {
                repo: &dir_ok,
                source: "feat",
                target: "main",
                squash: true,
            },
            &mut |_| Ok(()),
        )
        .expect("disjoint import conflict should auto-resolve during merge_tree::prepare");
        let content = git(
            &dir_ok,
            &["show", &format!("{}:src/lib.rs", prepared.new_commit)],
        );
        assert!(content.contains("use std::collections::HashMap;"));
        assert!(content.contains("use std::io;"));
        assert!(!content.contains("<<<<<<<"));
        let _ = std::fs::remove_dir_all(&dir_ok);

        // Fail-closed path: overlapping edit returns IntegrateFailure::Conflict.
        let (dir_fail, _, _) = setup_conflict_branches("merge-fail", true);
        let err = merge_tree::prepare(
            MergeRequest {
                repo: &dir_fail,
                source: "feat",
                target: "main",
                squash: true,
            },
            &mut |_| Ok(()),
        )
        .expect_err("overlapping edit must fail closed");
        assert!(
            matches!(err, IntegrateFailure::Conflict { .. }),
            "expected IntegrateFailure::Conflict, got {err:?}"
        );
        let _ = std::fs::remove_dir_all(&dir_fail);
    }

    #[test]
    fn stack_restack_auto_resolves_imports_and_fails_closed_on_overlap() {
        // Happy path: try_deterministic_replay_branch replays feat onto main resolving disjoint imports.
        let (dir_ok, main_oid, feat_oid) = setup_conflict_branches("restack-ok", false);
        let base_oid = git(&dir_ok, &["merge-base", &main_oid, &feat_oid]);
        let mut budget = DevMapFallbackBudget::per_landing();
        let replay = try_deterministic_replay_branch(
            &dir_ok,
            &main_oid,
            &base_oid,
            &feat_oid,
            &mut budget,
            &mut |_| Ok(()),
        )
        .expect("try_deterministic_replay_branch succeeds on disjoint import conflict");
        let new_tip = match replay {
            BranchReplay::NewTip(oid) => oid,
            other => panic!("expected BranchReplay::NewTip, got {other:?}"),
        };
        let content = git(&dir_ok, &["show", &format!("{new_tip}:src/lib.rs")]);
        assert!(content.contains("use std::collections::HashMap;"));
        assert!(content.contains("use std::io;"));
        assert!(!content.contains("<<<<<<<"));
        let _ = std::fs::remove_dir_all(&dir_ok);

        // Fail-closed path: overlapping edit stops with BranchReplay::Conflict.
        let (dir_fail, main_oid, feat_oid) = setup_conflict_branches("restack-fail", true);
        let base_oid = git(&dir_fail, &["merge-base", &main_oid, &feat_oid]);
        let mut budget = DevMapFallbackBudget::per_landing();
        let replay = try_deterministic_replay_branch(
            &dir_fail,
            &main_oid,
            &base_oid,
            &feat_oid,
            &mut budget,
            &mut |_| Ok(()),
        )
        .expect("try_deterministic_replay_branch fail-closed returns Ok(Conflict)");
        assert!(
            matches!(replay, BranchReplay::Conflict),
            "expected BranchReplay::Conflict, got {replay:?}"
        );
        let _ = std::fs::remove_dir_all(&dir_fail);
    }

    #[test]
    fn pr_dry_run_quarantine_check_reports_tier_or_fails_closed() {
        let (dir_ok, main_oid, feat_oid) = setup_conflict_branches("dryrun-ok", false);
        let mut budget = DevMapFallbackBudget::per_landing();
        let tiers =
            inspect_auto_resolve_fresh_quarantine(&dir_ok, &main_oid, &feat_oid, None, &mut budget)
                .expect("quarantine check ok");
        assert_eq!(tiers, Some(vec![ResolutionTier::Tier1Imports]));
        let _ = std::fs::remove_dir_all(&dir_ok);

        let (dir_fail, main_oid, feat_oid) = setup_conflict_branches("dryrun-fail", true);
        let mut budget = DevMapFallbackBudget::per_landing();
        let tiers = inspect_auto_resolve_fresh_quarantine(
            &dir_fail,
            &main_oid,
            &feat_oid,
            None,
            &mut budget,
        )
        .expect("quarantine check fail-closed");
        assert_eq!(tiers, None);
        let _ = std::fs::remove_dir_all(&dir_fail);
    }

    #[test]
    fn land_proposal_headless_supports_content_chunks_and_session_trailers() {
        let (dir, main_oid, feat_oid) = setup_conflict_branches("proposal", true);
        let repo_str = dir.to_string_lossy().to_string();
        let prop = land_proposals::create_proposal(
            &dir,
            &land_proposals::CreateProposalRequest {
                branch: "main".into(),
                tip_oid: main_oid.clone(),
                source_commit_oid: feat_oid.clone(),
                resolver: "test-resolver".into(),
                requested_by: "test-requester".into(),
                files: vec![
                    land_proposals::ProposedFileInput {
                        path: "src/lib.rs".into(),
                        mode: "100644".into(),
                        bytes: b"use std::collections::HashMap;\nuse std::fmt;\nuse std::io;\n\npub fn run() -> usize {\n    1\n}\n".to_vec(),
                    },
                    land_proposals::ProposedFileInput {
                        path: "src/overlap.rs".into(),
                        mode: "100644".into(),
                        bytes: b"pub const X: i32 = 42;\n".to_vec(),
                    },
                ],
                expected_old_oid: None,
            },
        )
        .expect("create_proposal");

        let outcome = land_proposal_headless(HeadlessProposalLandRequest {
            repo_path: repo_str,
            proposal_ref: prop.ref_name.clone(),
            target_branch: "main".into(),
            expected_proposal_commit_oid: Some(prop.proposal_commit_oid.clone()),
            expected_target_tip_oid: Some(main_oid),
            tree_oid: None,
            resolutions: vec![
                ProposalFileResolutionSpec {
                    file_path: "src/lib.rs".into(),
                    choice: "content".into(),
                    revision: None,
                    content: Some(
                        "use std::collections::HashMap;\nuse std::fmt;\nuse std::io;\n\npub fn run() -> usize {\n    99\n}\n"
                            .into(),
                    ),
                    chunks: None,
                    hold_reason: None,
                },
                ProposalFileResolutionSpec {
                    file_path: "src/overlap.rs".into(),
                    choice: "chunks".into(),
                    revision: None,
                    content: None,
                    chunks: Some(vec![ProposalChunkChoiceSpec {
                        kind: "accept_theirs".into(),
                        custom: None,
                    }]),
                    hold_reason: None,
                },
            ],
            held: false,
            resolver: Some("agent-r".into()),
            default_resolver: "cli",
            requested_by: Some("agent-a".into()),
            default_requested_by: "cli",
            commit_message: Some("Land resolved conflict with sessions".into()),
            session: Some(CommitSessionContext {
                session_id: "sess-author-1".into(),
                actor_kind: "claude".into(),
                transcript_path: None,
                summary: None,
            }),
            resolver_session: Some(CommitSessionContext {
                session_id: "sess-resolver-2".into(),
                actor_kind: "codex".into(),
                transcript_path: None,
                summary: None,
            }),
        })
        .expect("land_proposal_headless succeeds");

        let lib_text = git(
            &dir,
            &["show", &format!("{}:src/lib.rs", outcome.landed_oid)],
        );
        assert!(
            lib_text.contains("99"),
            "expected content choice: {lib_text}"
        );
        let overlap_text = git(
            &dir,
            &["show", &format!("{}:src/overlap.rs", outcome.landed_oid)],
        );
        assert!(
            overlap_text.contains("pub const X: i32 = 2;"),
            "expected chunks accept_theirs choice: {overlap_text}"
        );
        let msg = git(&dir, &["log", "-1", "--format=%B", &outcome.landed_oid]);
        assert!(
            msg.contains("sess-author-1"),
            "expected author session trailer in commit message:\n{msg}"
        );
        let note = git(
            &dir,
            &[
                "notes",
                "--ref=refs/notes/gitpulse/sessions",
                "show",
                &outcome.landed_oid,
            ],
        );
        assert!(
            note.contains("sess-author-1") && note.contains("sess-resolver-2"),
            "expected both author and resolver sessions in git notes:\n{note}"
        );

        let _ = git_captured(&dir, &["status", "--short"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
