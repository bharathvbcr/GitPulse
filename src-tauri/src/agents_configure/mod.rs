//! Backend for the lazy-loaded `Agents -> Configure` workspace:
//! - Repository rules discovery and trust-gated atomic editing (`rules`)
//! - Unified MCP server inventory, preview, and atomic apply (`mcp_servers`)
//! - Bundled skills browser and local MCP prompt overrides (`skills_prompts`)

pub mod mcp_servers;
pub mod rules;
pub mod skills_prompts;

use crate::ipc_error::{run_command_as, IpcError};
use crate::mcp::prompts::{CustomPromptDef, PromptOverride};
use mcp_servers::{McpInventory, McpServerMutation, McpWritePlan};
use rules::{RepoRuleFile, RepoRulesSnapshot};
use skills_prompts::SkillsAndPromptsSnapshot;

#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_agents_configure_rules_list(
    repo_path: String,
) -> Result<RepoRulesSnapshot, IpcError> {
    tokio::task::spawn_blocking(move || {
        run_command_as(Some("cmd_agents_configure_rules_list"), move || {
            rules::list_repo_rules(&repo_path)
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("rules list task failed: {e}")))?
}

#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_agents_configure_rule_save(
    repo_path: String,
    rel_path: String,
    content: String,
) -> Result<RepoRuleFile, IpcError> {
    tokio::task::spawn_blocking(move || {
        run_command_as(Some("cmd_agents_configure_rule_save"), move || {
            rules::save_repo_rule(&repo_path, &rel_path, &content)
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("rule save task failed: {e}")))?
}

#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_agents_configure_mcp_inventory(
    repo_path: Option<String>,
) -> Result<McpInventory, IpcError> {
    tokio::task::spawn_blocking(move || Ok(mcp_servers::list_mcp_inventory(repo_path.as_deref())))
        .await
        .map_err(|e| IpcError::from(format!("mcp inventory task failed: {e}")))?
}

#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_agents_configure_mcp_preview(
    repo_path: Option<String>,
    mutation: McpServerMutation,
) -> Result<McpWritePlan, IpcError> {
    tokio::task::spawn_blocking(move || {
        run_command_as(Some("cmd_agents_configure_mcp_preview"), move || {
            mcp_servers::preview_mcp_mutation(repo_path.as_deref(), &mutation)
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("mcp preview task failed: {e}")))?
}

#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_agents_configure_mcp_apply(
    repo_path: Option<String>,
    mutation: McpServerMutation,
) -> Result<McpInventory, IpcError> {
    tokio::task::spawn_blocking(move || {
        run_command_as(Some("cmd_agents_configure_mcp_apply"), move || {
            mcp_servers::apply_mcp_mutation(repo_path.as_deref(), &mutation)
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("mcp apply task failed: {e}")))?
}

#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_agents_configure_skills_prompts_list() -> Result<SkillsAndPromptsSnapshot, IpcError>
{
    tokio::task::spawn_blocking(move || Ok(skills_prompts::list_skills_and_prompts()))
        .await
        .map_err(|e| IpcError::from(format!("skills prompts list task failed: {e}")))?
}

#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_agents_configure_prompt_override_save(
    name: String,
    override_def: PromptOverride,
) -> Result<SkillsAndPromptsSnapshot, IpcError> {
    tokio::task::spawn_blocking(move || {
        run_command_as(
            Some("cmd_agents_configure_prompt_override_save"),
            move || skills_prompts::save_prompt_override(&name, override_def),
        )
    })
    .await
    .map_err(|e| IpcError::from(format!("prompt override save task failed: {e}")))?
}

#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_agents_configure_prompt_override_reset(
    name: String,
) -> Result<SkillsAndPromptsSnapshot, IpcError> {
    tokio::task::spawn_blocking(move || {
        run_command_as(
            Some("cmd_agents_configure_prompt_override_reset"),
            move || skills_prompts::reset_prompt_override(&name),
        )
    })
    .await
    .map_err(|e| IpcError::from(format!("prompt override reset task failed: {e}")))?
}

#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_agents_configure_custom_prompt_save(
    prompt: CustomPromptDef,
) -> Result<SkillsAndPromptsSnapshot, IpcError> {
    tokio::task::spawn_blocking(move || {
        run_command_as(Some("cmd_agents_configure_custom_prompt_save"), move || {
            skills_prompts::save_custom_prompt(prompt)
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("custom prompt save task failed: {e}")))?
}

#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_agents_configure_custom_prompt_delete(
    name: String,
) -> Result<SkillsAndPromptsSnapshot, IpcError> {
    tokio::task::spawn_blocking(move || {
        run_command_as(
            Some("cmd_agents_configure_custom_prompt_delete"),
            move || skills_prompts::delete_custom_prompt(&name),
        )
    })
    .await
    .map_err(|e| IpcError::from(format!("custom prompt delete task failed: {e}")))?
}
