//! Local-first PR workflow Tauri IPC commands promoted to Primary:
//! stacked PR computation (`cmd_compute_branch_stack`) and declarative
//! local automations (`cmd_automations_list`). Zero paywall, zero sign-in.

use super::*;
use crate::engine::stacked_pr::{compute_branch_stack, BranchStackPlan};
use crate::hooks::ops::automations::{
    load_rule_set, repo_automations_path, user_automations_path, LoadedRuleSet, RuleScope,
};

#[tauri::command(async)]
pub async fn cmd_compute_branch_stack(
    repo_path: String,
    base_branch: String,
    tip_branch: String,
    remote: String,
) -> Result<BranchStackPlan, IpcError> {
    off_thread(move || compute_branch_stack(&repo_path, &base_branch, &tip_branch, &remote)).await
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
