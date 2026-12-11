//! Thin offline IPC adapters for shared zero-paywall PR orchestration
//! (`waylode-pr-orchestration`): stacked PRs, read-only inspect pre-review,
//! local automations listing, and DevMap blast-radius Best-of-N race planning.
//!
//! Zero network calls, zero sign-in requirement, zero Keychain prompts.

use super::*;
use std::path::{Path, PathBuf};
use waylode_pr_orchestration::automations::{
    load_rule_set, repo_automations_path, user_automations_path, LoadedRuleSet, RuleScope,
};
use waylode_pr_orchestration::best_of_n::{
    plan_race, BestOfNRace, RaceCandidateSpec, RaceScoringWeights,
};
use waylode_pr_orchestration::pre_review::{
    build_pre_review_report, run_static_inspect_diff, PreReviewReport,
};
use waylode_pr_orchestration::stacked_pr::{
    compute_branch_stack_with, BranchStackPlan, GitExecutor,
};

struct PrimaryGitExecutor;

impl GitExecutor for PrimaryGitExecutor {
    fn validate_repo(&self, repo_path: &str) -> Result<PathBuf, String> {
        validate_repo(repo_path).map_err(|e| e.message().to_string())
    }

    fn git_text(&self, repo: &Path, args: &[&str]) -> Result<String, String> {
        git_text(repo, args).map_err(|e| e.message().to_string())
    }

    fn validate_ref_name(&self, name: &str) -> Result<(), String> {
        validate_ref_name(name).map_err(|e| e.message().to_string())
    }

    fn validate_oid(&self, oid: &str) -> Result<(), String> {
        crate::engine::git_writer::validate_oid(oid).map_err(|e| e.message().to_string())
    }
}

#[tauri::command(async)]
pub async fn cmd_compute_branch_stack(
    repo_path: String,
    base_branch: String,
    tip_branch: String,
    remote: String,
) -> Result<BranchStackPlan, IpcError> {
    off_thread(move || {
        compute_branch_stack_with(
            &PrimaryGitExecutor,
            &repo_path,
            &base_branch,
            &tip_branch,
            &remote,
        )
        .map_err(CommandError::from)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_best_of_n_plan(
    race_id: String,
    repo_path: String,
    base_ref: String,
    prompt: String,
    specs: Vec<RaceCandidateSpec>,
) -> Result<BestOfNRace, IpcError> {
    off_thread(move || {
        let canonical = validate_repo(&repo_path)?;
        let worktrees_root = canonical.join(".gitpulse").join("worktrees");
        plan_race(
            &race_id,
            &canonical,
            &worktrees_root,
            &base_ref,
            &prompt,
            &specs,
            RaceScoringWeights::default(),
        )
        .map_err(|e| CommandError::from(e.to_string()))
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_pre_review_scan(
    branch: String,
    base_oid: String,
    head_oid: String,
    diff_text: String,
) -> Result<PreReviewReport, IpcError> {
    off_thread(move || {
        let findings = run_static_inspect_diff(&diff_text);
        Ok(build_pre_review_report(
            &branch, &base_oid, &head_oid, findings, false,
        ))
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_automations_list(repo_path: String) -> Result<Vec<LoadedRuleSet>, IpcError> {
    off_thread(move || {
        let canonical = validate_repo(&repo_path)?;
        let mut sets = Vec::new();
        let repo_file = repo_automations_path(&canonical);
        if repo_file.exists() {
            sets.push(
                load_rule_set(&repo_file, RuleScope::Repository).map_err(CommandError::from)?,
            );
        }
        if let Some(cfg_dir) = crate::tool_config::default_config_dir() {
            if let Some(config_home) = cfg_dir.parent() {
                let user_file = user_automations_path(config_home);
                if user_file.exists() {
                    sets.push(
                        load_rule_set(&user_file, RuleScope::User).map_err(CommandError::from)?,
                    );
                }
            }
        }
        Ok(sets)
    })
    .await
}
