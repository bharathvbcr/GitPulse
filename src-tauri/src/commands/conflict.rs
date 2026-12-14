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
pub struct VerifyAndLandProposalInput {
    pub proposal_ref: String,
    pub target_branch: Option<String>,
    pub expected_proposal_commit_oid: Option<String>,
    pub expected_target_tip_oid: Option<String>,
    pub resolutions: Vec<ProposalFileResolutionInput>,
    pub origin: Option<String>,
    pub commit_message: Option<String>,
    pub squash: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyAndLandProposalOutcome {
    pub proposal_ref: String,
    pub target_branch: String,
    pub source_oid: String,
    pub landed_oid: String,
    pub already_landed: bool,
    pub proposal_dropped: bool,
    pub checkout_advanced: bool,
    pub checkout_note: Option<String>,
    pub green_ref_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropProposalOutcome {
    pub proposal_ref: String,
    pub dropped: bool,
}

/// Verifies a resolved ODB conflict proposal in scratch, evaluates `decide_land`,
/// and CAS-lands it onto `target_branch` through [`crate::engine::land_queue::global_land_queue`].
#[tauri::command(async)]
pub async fn cmd_verify_and_land_proposal(
    repo_path: String,
    request: VerifyAndLandProposalInput,
) -> Result<Guarded<VerifyAndLandProposalOutcome>, IpcError> {
    off_thread(move || {
        use crate::engine::land_proposals as lp;
        use crate::engine::land_queue::{
            global_land_queue, LandRequest, ProposalResolutionOrigin, ResolvedProposalLandInput,
        };

        crate::engine::process::mark_user_action(&repo_path);
        let repo = crate::engine::git_cli::validate_repo(&repo_path)?;
        lp::validate_proposal_ref(&request.proposal_ref)?;
        let pkg = lp::read_proposal_by_ref(&repo, &request.proposal_ref)?
            .ok_or_else(|| format!("Proposal ref {} does not exist", request.proposal_ref))?;

        let target_branch = match request
            .target_branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(branch) => branch.to_string(),
            None => lp::resolve_target_branch_for_proposal(&repo, &pkg.summary.branch_hash)?,
        };
        let target_ref = format!("refs/heads/{target_branch}");
        let policy = guard(
            &repo_path,
            &["git", "update-ref", "--no-deref", &target_ref],
        )?;

        let origin = match request.origin.as_deref().unwrap_or("human") {
            "human" => ProposalResolutionOrigin::Human,
            "cache" => ProposalResolutionOrigin::Cache,
            "model" => ProposalResolutionOrigin::Model,
            other => {
                return Err(format!(
                    "Unsupported proposal resolution origin {other:?}; expected 'human', 'model', or 'cache'"
                )
                .into());
            }
        };

        let mut land_req = LandRequest::new(
            repo.clone(),
            format!("proposal:{}", &pkg.summary.source_commit_oid[..8.min(pkg.summary.source_commit_oid.len())]),
            target_branch.clone(),
            pkg.summary.source_commit_oid.clone(),
        );
        land_req.verify_in_scratch = true;
        land_req.squash = request.squash.unwrap_or(false);
        land_req.commit_message = request.commit_message;
        land_req.resolved_proposal = Some(ResolvedProposalLandInput {
            proposal_ref: request.proposal_ref.clone(),
            expected_proposal_commit_oid: request.expected_proposal_commit_oid,
            expected_target_tip_oid: request.expected_target_tip_oid,
            resolutions: request
                .resolutions
                .into_iter()
                .map(|r| conflict_session::ProposalFileResolution {
                    file_path: r.file_path,
                    revision: r.revision,
                    choice: r.choice.into(),
                })
                .collect(),
            origin,
            held_reason: None,
            resolver: Some(match origin {
                ProposalResolutionOrigin::Human => "desktop-user".to_string(),
                ProposalResolutionOrigin::Cache => "cache".to_string(),
                ProposalResolutionOrigin::Model => pkg.summary.resolver.clone(),
            }),
            requested_by: Some("desktop-ui".to_string()),
        });

        let outcome = global_land_queue()
            .submit_static(land_req)
            .map_err(|err| CommandError::plain(err.to_string()))?;
        let proposal_dropped = lp::read_proposal_by_ref(&repo, &request.proposal_ref)?.is_none();

        Ok(Guarded {
            policy,
            output: VerifyAndLandProposalOutcome {
                proposal_ref: request.proposal_ref,
                target_branch: outcome.target_branch,
                source_oid: outcome.source_oid,
                landed_oid: outcome.landed_oid,
                already_landed: outcome.already_landed,
                proposal_dropped,
                checkout_advanced: outcome.checkout_advanced,
                checkout_note: outcome.checkout_note,
                green_ref_note: outcome.green_ref_note,
            },
        })
    })
    .await
}

/// Policy-gated atomic CAS deletion of an ODB conflict proposal ref.
#[tauri::command(async)]
pub async fn cmd_drop_conflict_proposal(
    repo_path: String,
    proposal_ref: String,
) -> Result<Guarded<DropProposalOutcome>, IpcError> {
    off_thread(move || {
        use crate::engine::land_proposals as lp;

        crate::engine::process::mark_user_action(&repo_path);
        let repo = crate::engine::git_cli::validate_repo(&repo_path)?;
        lp::validate_proposal_ref(&proposal_ref)?;
        let policy = guard(
            &repo_path,
            &["git", "update-ref", "-d", "--no-deref", &proposal_ref],
        )?;
        let dropped = lp::drop_proposal_by_ref(&repo, &proposal_ref)?;
        Ok(Guarded {
            policy,
            output: DropProposalOutcome {
                proposal_ref,
                dropped,
            },
        })
    })
    .await
}

#[cfg(test)]
#[path = "conflict_tests.rs"]
mod tests;
