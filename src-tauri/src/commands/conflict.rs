// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Merge conflict sessions: snapshot, save, preview.

use super::*;
use crate::ipc_error::CommandError;

#[tauri::command(async)]
pub async fn cmd_conflict_snapshot(
    repo_path: String,
    file_path: String,
) -> Result<ConflictSnapshot, IpcError> {
    off_thread(move || conflict_session::snapshot(&repo_path, &file_path)).await
}

#[tauri::command(async)]
pub async fn cmd_save_conflict(
    repo_path: String,
    request: ConflictSaveRequest,
) -> Result<Guarded<ConflictSaveOutcome>, IpcError> {
    off_thread(move || {
        save_conflict_folded(
            &repo_path,
            &request,
            |file, op| guard_file(&repo_path, file, op),
            |argv| guard(&repo_path, argv),
        )
    })
    .await
}

/// Saves a conflict resolution with every judged line, the target file's
/// included, folded into one verdict. Authorizes the literal target and the
/// exact object/index commands; the native transaction builds argv once for
/// judging and execution.
pub(super) fn save_conflict_folded(
    repo_path: &str,
    request: &ConflictSaveRequest,
    judge_file: impl Fn(&str, &str) -> Result<crate::harness::PolicyVerdict, String>,
    judge_command: impl Fn(&[&str]) -> Result<crate::harness::PolicyVerdict, String>,
) -> Result<Guarded<ConflictSaveOutcome>, CommandError> {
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
    Ok(Guarded { policy, output })
}

#[tauri::command(async)]
pub fn cmd_preview_conflict(document: ConflictDocument) -> Result<String, IpcError> {
    ConflictResolver::render_preview(&document).map_err(IpcError::from)
}

#[tauri::command(async)]
pub async fn cmd_get_mergetool_config(
    repo_path: String,
) -> Result<crate::engine::git_writer::MergetoolConfig, IpcError> {
    off_thread(move || GitWriter::get_mergetool_config(&repo_path)).await
}

#[tauri::command(async)]
pub async fn cmd_launch_mergetool(
    repo_path: String,
    file_path: String,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        crate::engine::process::mark_user_action(&repo_path);
        let argv = GitWriter::launch_mergetool_argv(&file_path);
        let policy = guard(&repo_path, &GitWriter::argv_refs(&argv))?;
        let output = GitWriter::launch_mergetool(&repo_path, &file_path)?;
        Ok(Guarded { policy, output })
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_bulk_resolve_conflicts(
    repo_path: String,
    paths: Vec<String>,
    side: crate::engine::git_writer::BulkResolveSide,
) -> Result<Guarded<crate::engine::git_writer::BulkResolveConflictsOutcome>, IpcError> {
    off_thread(move || {
        crate::engine::process::mark_user_action(&repo_path);
        let side_flag = match side {
            crate::engine::git_writer::BulkResolveSide::Ours => "--ours",
            crate::engine::git_writer::BulkResolveSide::Theirs => "--theirs",
        };
        let mut argv: Vec<&str> = Vec::with_capacity(paths.len() + 4);
        argv.extend(["git", "checkout", side_flag, "--"]);
        for path in &paths {
            argv.push(path.as_str());
        }
        let policy = guard(&repo_path, &argv)?;
        let output = GitWriter::bulk_resolve_conflicts(&repo_path, &paths, side)?;
        Ok(Guarded { policy, output })
    })
    .await
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ProposalResolutionChoiceInput {
    AcceptProposal,
    SessionChoice(crate::diff::conflict_session::ConflictFileChoice),
}

impl From<ProposalResolutionChoiceInput> for conflict_session::ProposalResolutionChoice {
    fn from(value: ProposalResolutionChoiceInput) -> Self {
        match value {
            ProposalResolutionChoiceInput::AcceptProposal => Self::AcceptProposal,
            ProposalResolutionChoiceInput::SessionChoice(choice) => Self::SessionChoice(choice),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalFileResolutionInput {
    pub file_path: String,
    pub revision: Option<String>,
    pub choice: ProposalResolutionChoiceInput,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildProposalTreeInput {
    pub proposal_ref: String,
    pub expected_proposal_commit_oid: Option<String>,
    pub target_tip_oid: Option<String>,
    pub resolutions: Vec<ProposalFileResolutionInput>,
}

/// Lists all valid parked ODB conflict proposals under `refs/gitpulse/proposals/`
/// (or scoped to `branch`), sorted newest first without diagnostic inventory truncation.
#[tauri::command(async)]
pub async fn cmd_list_conflict_proposals(
    repo_path: String,
    branch: Option<String>,
) -> Result<crate::engine::land_proposals::ProposalListReport, IpcError> {
    off_thread(move || {
        let repo = crate::engine::git_cli::validate_repo(&repo_path)?;
        let branch_filter = branch.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if let Some(name) = branch_filter {
            validate_ref_name(name)?;
        }
        crate::engine::land_proposals::list_proposals_report(&repo, branch_filter)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_load_conflict_proposal(
    repo_path: String,
    proposal_ref: String,
) -> Result<conflict_session::ProposalSessionSnapshot, IpcError> {
    off_thread(move || conflict_session::load_proposal_for_session(&repo_path, &proposal_ref)).await
}

#[tauri::command(async)]
pub async fn cmd_build_resolved_proposal_tree(
    repo_path: String,
    request: BuildProposalTreeInput,
) -> Result<conflict_session::ResolvedProposalTree, IpcError> {
    off_thread(move || {
        crate::engine::process::mark_user_action(&repo_path);
        let engine_req = conflict_session::BuildProposalTreeRequest {
            proposal_ref: request.proposal_ref,
            expected_proposal_commit_oid: request.expected_proposal_commit_oid,
            target_tip_oid: request.target_tip_oid,
            resolutions: request
                .resolutions
                .into_iter()
                .map(|r| conflict_session::ProposalFileResolution {
                    file_path: r.file_path,
                    revision: r.revision,
                    choice: r.choice.into(),
                })
                .collect(),
        };
        conflict_session::build_resolved_proposal_tree(&repo_path, &engine_req)
    })
    .await
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LandResolvedProposalInput {
    pub proposal_ref: String,
    pub target_branch: String,
    pub expected_proposal_commit_oid: Option<String>,
    pub expected_target_tip_oid: Option<String>,
    pub tree_oid: Option<String>,
    #[serde(default)]
    pub resolutions: Vec<ProposalFileResolutionInput>,
    pub resolver: Option<String>,
    pub requested_by: Option<String>,
    pub commit_message: Option<String>,
}

/// Verifies a resolved conflict proposal tree in scratch, evaluates `decide_land`,
/// atomically CAS-lands onto `target_branch`, and drops the parked proposal ref.
#[tauri::command(async)]
pub async fn cmd_land_resolved_proposal(
    repo_path: String,
    request: LandResolvedProposalInput,
) -> Result<crate::engine::land_queue::ResolvedProposalLandOutcome, IpcError> {
    off_thread(move || {
        use crate::engine::land_proposals::{
            extract_conflict_keys, read_proposal_by_ref, ConflictFileKey, FileResolutionVerdict,
            LandAnswer,
        };
        use crate::engine::land_queue::{global_land_queue, ResolvedProposalLandRequest};
        use std::collections::HashMap;

        crate::engine::process::mark_user_action(&repo_path);
        let repo = crate::engine::git_cli::validate_repo(&repo_path)?;
        let pkg = read_proposal_by_ref(&repo, &request.proposal_ref)?
            .ok_or_else(|| format!("Proposal ref {} does not exist", request.proposal_ref))?;

        let (tree_oid, expected_target_tip_oid, keys) = if let Some(tree_oid) = request.tree_oid {
            let target_tip = request
                .expected_target_tip_oid
                .unwrap_or_else(|| pkg.summary.tip_oid.clone());
            let keys = extract_conflict_keys(&repo, &target_tip, &pkg.summary.source_commit_oid)?;
            (tree_oid, target_tip, keys)
        } else {
            let engine_req = conflict_session::BuildProposalTreeRequest {
                proposal_ref: request.proposal_ref.clone(),
                expected_proposal_commit_oid: request.expected_proposal_commit_oid.clone(),
                target_tip_oid: request.expected_target_tip_oid.clone(),
                resolutions: request
                    .resolutions
                    .iter()
                    .cloned()
                    .map(|r| conflict_session::ProposalFileResolution {
                        file_path: r.file_path,
                        revision: r.revision,
                        choice: r.choice.into(),
                    })
                    .collect(),
            };
            let built = conflict_session::build_resolved_proposal_tree(&repo_path, &engine_req)?;
            (built.tree_oid, built.target_tip_oid, built.keys)
        };

        let choice_by_path: HashMap<&str, &ProposalResolutionChoiceInput> = request
            .resolutions
            .iter()
            .map(|r| (r.file_path.as_str(), &r.choice))
            .collect();

        let mut verdicts: Vec<FileResolutionVerdict> = keys
            .into_iter()
            .map(|key| match choice_by_path.get(key.path.as_str()) {
                Some(ProposalResolutionChoiceInput::SessionChoice(_)) => {
                    FileResolutionVerdict::resolved_by_rule(key, None, None)
                }
                _ => FileResolutionVerdict::proposed_by_model(key, None, None),
            })
            .collect();
        if verdicts.is_empty() {
            verdicts.push(FileResolutionVerdict::proposed_by_model(
                ConflictFileKey::new(
                    "proposal",
                    "0".repeat(40),
                    "0".repeat(40),
                    "0".repeat(40),
                    "100644",
                    "100644",
                    "100644",
                ),
                None,
                None,
            ));
        }

        let resolver = request
            .resolver
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                (!pkg.summary.resolver.trim().is_empty()).then(|| pkg.summary.resolver.clone())
            })
            .unwrap_or_else(|| "conflict-editor".to_string());
        let requested_by = request
            .requested_by
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                (!pkg.summary.requested_by.trim().is_empty())
                    .then(|| pkg.summary.requested_by.clone())
            })
            .unwrap_or_else(|| "user".to_string());

        global_land_queue()
            .land_resolved_proposal(ResolvedProposalLandRequest {
                repo,
                proposal_ref: request.proposal_ref,
                target_branch: request.target_branch,
                expected_proposal_commit_oid: request.expected_proposal_commit_oid,
                expected_target_tip_oid,
                tree_oid,
                answer: LandAnswer { files: verdicts },
                resolver,
                requested_by,
                commit_message: request.commit_message,
                cancel: None,
            })
            .map_err(|err| CommandError::from(err.to_string()))
    })
    .await
}

#[cfg(test)]
#[path = "conflict_tests.rs"]
mod tests;
