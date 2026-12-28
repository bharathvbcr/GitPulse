// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shared local-first deterministic conflict resolution and proposal landing service.
//!
//! Used across desktop Tauri commands, MCP (`waylode_resolve_conflicts`,
//! `waylode_land_proposals`), `waylode-worktree`, the unified `waylode` CLI,
//! single-branch merges, stack restacks, and PR merge-train dry-runs.
//!
//! All resolution runs 100% locally on Git blobs and local DevMap spans with
//! zero network calls and zero LLM invocations, failing closed on binary files,
//! size limits, stale DevMap hashes, overlapping edits, budget exhaustion, or
//! remaining conflict markers.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::diff::conflict::ConflictResolutionChoice;
use crate::diff::conflict_session::{
    self, build_proposal_tree_for_landing, BuildProposalTreeRequest, ConflictFileChoice,
    ConflictSaveOutcome, ConflictSaveRequest, ProposalFileResolution, ProposalResolutionChoice,
};
use crate::engine::conflict_resolver::{
    resolve_conflict_file_with_reason, resolve_conflict_file_within, DevMapFallbackBudget,
    ResolutionTier,
};
use crate::engine::git_cli::{git_captured, validate_repo, without_lazy_fetch};
use crate::engine::git_writer::CommitSessionContext;
use crate::engine::land_proposals::{
    self, inspect_merge_conflicts_in_quarantine_with_base, is_full_lowercase_oid,
    materialize_resolved_tree_in_quarantine, materialize_resolved_tree_in_repo,
    quarantine_alternates, read_blob_from_quarantine, ConflictFileKey, FileResolutionVerdict,
    LandAnswer, ProposedFileInput, ResolutionOrigin, MAX_PROPOSAL_FILE_BYTES,
};
use crate::engine::land_queue::{
    global_land_queue, ResolvedProposalLandOutcome, ResolvedProposalLandRequest,
};
use crate::engine::object_quarantine::ObjectQuarantine;
use crate::harness::{GateArgv, HostCommand, HostRoute, PolicyStatus, PolicyVerdict};
use crate::ipc_error::CommandError;

/// Strictest-verdict accumulator shared across desktop, MCP, and CLI conflict
/// resolution flows so a warning or block on an early file is never masked by
/// a later clean verdict.
#[derive(Default)]
pub struct ServiceVerdictFold(RefCell<Option<PolicyVerdict>>);

impl ServiceVerdictFold {
    pub fn record(&self, verdict: PolicyVerdict) {
        let mut slot = self.0.borrow_mut();
        *slot = Some(match slot.take() {
            Some(previous) => strictest_verdict(previous, verdict),
            None => verdict,
        });
    }

    pub fn finish(self) -> Option<PolicyVerdict> {
        self.0.into_inner()
    }
}

fn strictest_verdict(a: PolicyVerdict, b: PolicyVerdict) -> PolicyVerdict {
    use PolicyStatus::*;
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
    if rank(&a) >= rank(&b) {
        a
    } else {
        b
    }
}

/// Preview of deterministic Tier 1 / Tier 2 conflict auto-resolution for one
/// working-tree file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoResolveFilePreview {
    pub file_path: String,
    pub revision: String,
    pub resolved: bool,
    pub tier: Option<ResolutionTier>,
    pub reason: Option<String>,
    pub resolved_text: Option<String>,
}

/// Optimistic concurrency revision pin for one conflicted file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoResolveBatchFileInput {
    pub file_path: String,
    pub revision: String,
}

/// Request to preview or apply deterministic auto-resolution across conflicted
/// working-tree files.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoResolveAllRequest {
    pub apply: bool,
    #[serde(default)]
    pub expected_revisions: Vec<AutoResolveBatchFileInput>,
}

/// Per-file outcome of a preview or apply pass.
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

/// Summary outcome of previewing or applying deterministic conflict resolution
/// across one or all conflicted files in a worktree.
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

/// Saves a single conflict resolution while folding every file and git command
/// policy verdict into one [`PolicyVerdict`].
pub fn save_conflict_with_verdict(
    repo_path: &str,
    request: &ConflictSaveRequest,
    judge_file: impl Fn(&str, &str) -> Result<PolicyVerdict, String>,
    judge_command: impl Fn(&GateArgv<'_>) -> Result<PolicyVerdict, String>,
) -> Result<(PolicyVerdict, ConflictSaveOutcome), CommandError> {
    let fold = ServiceVerdictFold::default();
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

/// Evaluates deterministic Tier 1 / Tier 2 conflict resolution for one
/// conflicted working-tree file without modifying the working tree or index.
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
/// conflicted files in a worktree.
pub fn auto_resolve_all_conflicts_with_gate(
    repo_path: &str,
    request: &AutoResolveAllRequest,
    judge_file: impl Fn(&str, &str) -> Result<PolicyVerdict, String>,
    judge_command: impl Fn(&GateArgv<'_>) -> Result<PolicyVerdict, String>,
) -> Result<AutoResolveAllOutcome, CommandError> {
    auto_resolve_conflicts_with_gate(repo_path, request, None, judge_file, judge_command)
}

/// Previews or applies deterministic Tier 1 / Tier 2 auto-resolution across all
/// conflicted files in a worktree, or a single `file_filter` path when given.
///
/// When `request.apply` is `true`, validates every eligible file's revision
/// token before writing any file so stale previews fail closed cleanly, and
/// routes every write and index update through `judge_file` and `judge_command`.
pub fn auto_resolve_conflicts_with_gate(
    repo_path: &str,
    request: &AutoResolveAllRequest,
    file_filter: Option<&str>,
    judge_file: impl Fn(&str, &str) -> Result<PolicyVerdict, String>,
    judge_command: impl Fn(&GateArgv<'_>) -> Result<PolicyVerdict, String>,
) -> Result<AutoResolveAllOutcome, CommandError> {
    let repo = validate_repo(repo_path)?;
    let all_conflicted = conflict_session::list_conflicted_paths(repo_path)?;
    let conflicted_paths: Vec<String> = match file_filter.map(str::trim).filter(|s| !s.is_empty()) {
        Some(target) => {
            if !all_conflicted.iter().any(|p| p == target) {
                return Err(CommandError::plain(format!(
                    "File {target:?} is not currently conflicted in this worktree"
                )));
            }
            vec![target.to_string()]
        }
        None => all_conflicted,
    };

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

    let fold = ServiceVerdictFold::default();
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
        match save_conflict_with_verdict(repo_path, &save_req, &judge_file, &judge_command) {
            Ok((verdict, output)) => {
                fold.record(verdict);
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

// ── Shared ODB Deterministic Conflict Resolution ─────────────────────────────

/// One file deterministically resolved in an ODB merge or restack replay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OdbResolvedFile {
    pub path: String,
    pub tier: ResolutionTier,
    pub mode: String,
    pub bytes: Vec<u8>,
}

/// Outcome of attempting deterministic Tier 1 / Tier 2 resolution on an ODB
/// 3-way merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OdbConflictResolutionOutcome {
    /// Merge had no conflicts at all.
    Clean { tree_oid: String },
    /// Every conflicted file resolved deterministically and a marker-free tree
    /// was materialized.
    AutoResolved {
        resolved_tree_oid: String,
        files: Vec<OdbResolvedFile>,
    },
    /// At least one conflicted file could not be resolved deterministically
    /// (or the conflict had no file-level stage entries). Failed closed.
    Unresolved {
        conflict_files: Vec<String>,
        reason: String,
    },
}

/// Runs read-only deterministic Tier 1 / Tier 2 conflict resolution inside an
/// existing [`ObjectQuarantine`] (never mutating the main repo ODB, index, or
/// working tree).
///
/// When all conflicted files resolve deterministically, materializes the
/// resolved tree inside `quarantine` so callers (such as `plan_dry_run`) can
/// build speculative commits on top of it.
pub(crate) fn resolve_odb_merge_conflicts_in_quarantine(
    repo: &Path,
    quarantine: &ObjectQuarantine,
    alternates: &OsStr,
    ours_commit: &str,
    theirs_commit: &str,
    merge_base_override: Option<&str>,
    budget: &mut DevMapFallbackBudget,
) -> Result<OdbConflictResolutionOutcome, CommandError> {
    let inspection = inspect_merge_conflicts_in_quarantine_with_base(
        repo,
        quarantine,
        alternates,
        ours_commit,
        theirs_commit,
        merge_base_override,
    )?;

    if inspection.clean {
        return Ok(OdbConflictResolutionOutcome::Clean {
            tree_oid: inspection.merged_tree_oid,
        });
    }

    if inspection.conflict_without_file || inspection.conflicts.is_empty() {
        return Ok(OdbConflictResolutionOutcome::Unresolved {
            conflict_files: inspection
                .conflicts
                .iter()
                .map(|c| c.key.path.clone())
                .collect(),
            reason:
                "Merge conflict includes structural/non-file conflicts that cannot be auto-resolved"
                    .into(),
        });
    }

    let mut resolved_files: Vec<OdbResolvedFile> = Vec::with_capacity(inspection.conflicts.len());
    let mut resolved_inputs: Vec<ProposedFileInput> =
        Vec::with_capacity(inspection.conflicts.len());
    let mut unresolved_paths: Vec<String> = Vec::new();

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

        if outcome.verdict.is_resolved_by_rule() {
            if let (Some(tier), Some(bytes)) = (outcome.tier, outcome.verdict.resolved_bytes) {
                let mode = outcome
                    .verdict
                    .resolved_mode
                    .filter(|m| matches!(m.as_str(), "100644" | "100755" | "120000"))
                    .unwrap_or_else(|| "100644".to_string());
                resolved_inputs.push(ProposedFileInput {
                    path: conflict.key.path.clone(),
                    mode: mode.clone(),
                    bytes: bytes.clone(),
                });
                resolved_files.push(OdbResolvedFile {
                    path: conflict.key.path.clone(),
                    tier,
                    mode,
                    bytes,
                });
                continue;
            }
        }
        unresolved_paths.push(conflict.key.path.clone());
    }

    if !unresolved_paths.is_empty() {
        return Ok(OdbConflictResolutionOutcome::Unresolved {
            conflict_files: unresolved_paths,
            reason: "One or more conflicted files require manual resolution".into(),
        });
    }

    let resolved_tree_oid = materialize_resolved_tree_in_quarantine(
        repo,
        quarantine,
        alternates,
        &inspection.merged_tree_oid,
        &resolved_inputs,
    )?;

    Ok(OdbConflictResolutionOutcome::AutoResolved {
        resolved_tree_oid,
        files: resolved_files,
    })
}

/// Evaluates deterministic Tier 1 / Tier 2 conflict resolution in a fresh
/// [`ObjectQuarantine`], and ONLY when every conflicted file resolves
/// deterministically, writes the resolved blobs and tree into `repo`'s ODB
/// under `gate`.
///
/// If `existing_repo_merged_tree` is `Some(tree_oid)`, patches that tree in
/// `repo` directly. If `None`, runs a gated `git merge-tree --write-tree` in
/// `repo` only after quarantine confirms full resolution.
pub(crate) fn resolve_odb_merge_conflicts_into_repo(
    repo: &Path,
    ours_commit: &str,
    theirs_commit: &str,
    merge_base_override: Option<&str>,
    existing_repo_merged_tree: Option<&str>,
    budget: &mut DevMapFallbackBudget,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<OdbConflictResolutionOutcome, CommandError> {
    let quarantine = ObjectQuarantine::new(repo).map_err(|e| CommandError::plain(e.to_string()))?;
    let alternates = quarantine_alternates(repo)?;

    let quarantined = resolve_odb_merge_conflicts_in_quarantine(
        repo,
        &quarantine,
        &alternates,
        ours_commit,
        theirs_commit,
        merge_base_override,
        budget,
    )?;

    match quarantined {
        OdbConflictResolutionOutcome::Unresolved { .. } => Ok(quarantined),
        OdbConflictResolutionOutcome::Clean { .. } => {
            if let Some(tree) = existing_repo_merged_tree {
                return Ok(OdbConflictResolutionOutcome::Clean {
                    tree_oid: tree.to_string(),
                });
            }
            let repo_tree = run_gated_merge_tree_in_repo(
                repo,
                ours_commit,
                theirs_commit,
                merge_base_override,
                gate,
            )?;
            Ok(OdbConflictResolutionOutcome::Clean {
                tree_oid: repo_tree,
            })
        }
        OdbConflictResolutionOutcome::AutoResolved { files, .. } => {
            let base_tree = match existing_repo_merged_tree {
                Some(tree) => tree.to_string(),
                None => run_gated_merge_tree_in_repo(
                    repo,
                    ours_commit,
                    theirs_commit,
                    merge_base_override,
                    gate,
                )?,
            };
            let resolved_inputs: Vec<ProposedFileInput> = files
                .iter()
                .map(|f| ProposedFileInput {
                    path: f.path.clone(),
                    mode: f.mode.clone(),
                    bytes: f.bytes.clone(),
                })
                .collect();
            let resolved_tree_oid =
                materialize_resolved_tree_in_repo(repo, &base_tree, &resolved_inputs, gate)?;
            Ok(OdbConflictResolutionOutcome::AutoResolved {
                resolved_tree_oid,
                files,
            })
        }
    }
}

fn run_gated_merge_tree_in_repo(
    repo: &Path,
    ours_commit: &str,
    theirs_commit: &str,
    merge_base_override: Option<&str>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<String, CommandError> {
    let mut cmd = HostCommand::git(["merge-tree", "--write-tree", "--no-messages"]);
    let mut args: Vec<&str> = vec!["merge-tree", "--write-tree", "--no-messages"];
    if let Some(base) = merge_base_override {
        cmd = cmd.word("--merge-base").oid(base);
        args.push("--merge-base");
        args.push(base);
    }
    cmd = cmd.oid(ours_commit).oid(theirs_commit);
    args.push(ours_commit);
    args.push(theirs_commit);
    gate(&cmd.args())?;

    let run =
        without_lazy_fetch(|| git_captured(repo, &args))?.require_complete("git merge-tree")?;
    if !matches!(run.status_code, 0 | 1) {
        return Err(CommandError::plain(format!(
            "git merge-tree exited {}: {}",
            run.status_code,
            String::from_utf8_lossy(&run.stderr).trim()
        )));
    }
    let tree_oid = String::from_utf8_lossy(&run.stdout)
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .to_string();
    if !is_full_lowercase_oid(&tree_oid) {
        return Err(CommandError::plain(format!(
            "git merge-tree returned invalid tree OID {tree_oid:?}"
        )));
    }
    Ok(tree_oid)
}

// ── Shared Proposal Resolution & Landing Helpers ─────────────────────────────

/// Per-chunk resolution choice accepted from MCP and CLI JSON payloads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProposalChunkChoiceInput {
    pub choice: String,
    #[serde(default)]
    pub custom: Option<String>,
}

/// Per-file proposal resolution input accepted by MCP, `waylode-worktree`, and
/// the unified `waylode` CLI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProposalResolutionInput {
    pub file_path: String,
    pub choice: String,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub chunks: Option<Vec<ProposalChunkChoiceInput>>,
    #[serde(default)]
    pub hold_reason: Option<String>,
}

/// Parses a single chunk choice string + optional custom text into
/// [`ConflictResolutionChoice`].
pub fn parse_chunk_choice(
    input: &ProposalChunkChoiceInput,
) -> Result<ConflictResolutionChoice, String> {
    match input.choice.as_str() {
        "accept_ours" | "AcceptOurs" | "ours" => Ok(ConflictResolutionChoice::AcceptOurs),
        "accept_theirs" | "AcceptTheirs" | "theirs" => Ok(ConflictResolutionChoice::AcceptTheirs),
        "accept_both_ours_first" | "AcceptBothOursFirst" | "both_ours_first" => {
            Ok(ConflictResolutionChoice::AcceptBothOursFirst)
        }
        "accept_both_theirs_first" | "AcceptBothTheirsFirst" | "both_theirs_first" => {
            Ok(ConflictResolutionChoice::AcceptBothTheirsFirst)
        }
        "custom" | "Custom" => {
            let text = input
                .custom
                .clone()
                .ok_or_else(|| "chunk choice 'custom' requires a 'custom' string".to_string())?;
            if text.len() > MAX_PROPOSAL_FILE_BYTES {
                return Err(format!(
                    "custom chunk content exceeds {MAX_PROPOSAL_FILE_BYTES} bytes"
                ));
            }
            Ok(ConflictResolutionChoice::Custom(text))
        }
        other => Err(format!(
            "unsupported chunk resolution choice {other:?} (expected accept_ours, accept_theirs, accept_both_ours_first, accept_both_theirs_first, or custom)"
        )),
    }
}

/// Parses a [`ProposalResolutionInput`] into a [`ProposalFileResolution`].
pub fn parse_proposal_resolution_input(
    item: &ProposalResolutionInput,
) -> Result<ProposalFileResolution, String> {
    let choice = match item.choice.as_str() {
        "accept_proposal" => ProposalResolutionChoice::AcceptProposal,
        "ours" => ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Ours),
        "theirs" => ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Theirs),
        "content" => {
            let text = item.content.clone().ok_or_else(|| {
                format!(
                    "proposal resolution choice 'content' for {} requires a 'content' string",
                    item.file_path
                )
            })?;
            if text.len() > MAX_PROPOSAL_FILE_BYTES {
                return Err(format!(
                    "proposal resolution content for {} exceeds {MAX_PROPOSAL_FILE_BYTES} bytes",
                    item.file_path
                ));
            }
            ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Content(text))
        }
        "chunks" => {
            let raw_chunks = item.chunks.as_ref().ok_or_else(|| {
                format!(
                    "proposal resolution choice 'chunks' for {} requires a non-empty 'chunks' array",
                    item.file_path
                )
            })?;
            if raw_chunks.is_empty() {
                return Err(format!(
                    "proposal resolution choice 'chunks' for {} requires at least one chunk choice",
                    item.file_path
                ));
            }
            let mut parsed = Vec::with_capacity(raw_chunks.len());
            for chunk in raw_chunks {
                parsed.push(parse_chunk_choice(chunk)?);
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
        file_path: item.file_path.clone(),
        revision: item.revision.clone(),
        choice,
    })
}

/// Request for landing a parked conflict proposal via the shared service.
pub struct LandProposalServiceRequest {
    pub repo_path: String,
    pub proposal_ref: String,
    pub target_branch: String,
    pub expected_proposal_commit_oid: Option<String>,
    pub expected_target_tip_oid: Option<String>,
    pub tree_oid: Option<String>,
    pub resolutions: Vec<ProposalResolutionInput>,
    pub held: bool,
    pub resolver: Option<String>,
    pub default_resolver: String,
    pub requested_by: Option<String>,
    pub default_requested_by: String,
    pub commit_message: Option<String>,
    pub session: Option<CommitSessionContext>,
    pub resolver_session: Option<CommitSessionContext>,
}

/// Verifies, builds, gates, and CAS-lands a parked ODB conflict proposal with
/// full support for `accept_proposal`, `ours`, `theirs`, `content`, and
/// `chunks` choices plus `session` and `resolver_session` attribution.
pub fn land_proposal_with_resolutions(
    req: LandProposalServiceRequest,
) -> Result<ResolvedProposalLandOutcome, String> {
    land_proposal_with_resolutions_on_route(req, HostRoute::Unmarked)
}

pub(crate) fn land_proposal_with_resolutions_on_route(
    req: LandProposalServiceRequest,
    route: HostRoute,
) -> Result<ResolvedProposalLandOutcome, String> {
    crate::repository_trust::require(Path::new(&req.repo_path))
        .map_err(CommandError::into_message)?;
    let repo = validate_repo(&req.repo_path).map_err(CommandError::into_message)?;
    land_proposals::validate_proposal_ref(&req.proposal_ref).map_err(CommandError::into_message)?;

    let target_branch = req
        .target_branch
        .trim()
        .strip_prefix("refs/heads/")
        .unwrap_or_else(|| req.target_branch.trim())
        .to_string();
    if target_branch.is_empty() {
        return Err("target_branch must be non-empty".to_string());
    }

    let target_ref = format!("refs/heads/{target_branch}");
    route.guard(
        &req.repo_path,
        &HostCommand::git(["update-ref"])
            .reference(&target_ref)
            .line(),
    )?;

    let pkg = land_proposals::read_proposal_by_ref(&repo, &req.proposal_ref)
        .map_err(CommandError::into_message)?
        .ok_or_else(|| format!("proposal ref {} does not exist", req.proposal_ref))?;

    if req.resolutions.is_empty() {
        return Err(
            "action 'land' requires per-file resolutions; tree_oid only checks the tree they build"
                .to_string(),
        );
    }

    let mut parsed_resolutions = Vec::with_capacity(req.resolutions.len());
    let mut choice_by_path: HashMap<String, (&str, Option<String>)> =
        HashMap::with_capacity(req.resolutions.len());
    for item in &req.resolutions {
        parsed_resolutions.push(parse_proposal_resolution_input(item)?);
        choice_by_path.insert(
            item.file_path.clone(),
            (item.choice.as_str(), item.hold_reason.clone()),
        );
    }

    let built = build_proposal_tree_for_landing(
        &req.repo_path,
        &BuildProposalTreeRequest {
            proposal_ref: req.proposal_ref.clone(),
            expected_proposal_commit_oid: req.expected_proposal_commit_oid.clone(),
            target_tip_oid: req.expected_target_tip_oid.clone(),
            resolutions: parsed_resolutions,
        },
        req.tree_oid.as_deref(),
    )
    .map_err(CommandError::into_message)?;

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
                FileResolutionVerdict::held(key, ResolutionOrigin::Model, reason.to_string())
            } else if req.held {
                FileResolutionVerdict::held(key, ResolutionOrigin::Model, "held for manual review")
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
                ResolutionOrigin::Model,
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
        .unwrap_or(req.default_resolver);
    let requested_by = req
        .requested_by
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            (!pkg.summary.requested_by.trim().is_empty()).then(|| pkg.summary.requested_by.clone())
        })
        .unwrap_or(req.default_requested_by);

    global_land_queue()
        .land_resolved_proposal(ResolvedProposalLandRequest {
            repo,
            proposal_ref: req.proposal_ref,
            target_branch,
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
        .map_err(|err| err.to_string())
}
