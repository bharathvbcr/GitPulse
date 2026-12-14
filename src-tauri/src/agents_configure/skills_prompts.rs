//! Bundled skills browser and local MCP prompt overrides / custom prompts store.

use crate::ipc_error::CommandError;
use crate::mcp::prompts::{self, BuiltinPromptInfo, CustomPromptDef, PromptOverride};
use crate::mcp::resources;
use crate::workbench::agy_plugin::{bundled_skills, BundledSkill};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillsAndPromptsSnapshot {
    pub config_path: Option<String>,
    pub skills: Vec<BundledSkill>,
    pub builtin_prompts: Vec<BuiltinPromptInfo>,
    pub overrides: BTreeMap<String, PromptOverride>,
    pub custom_prompts: Vec<CustomPromptDef>,
    pub available_facets: Vec<String>,
}

pub fn list_skills_and_prompts() -> SkillsAndPromptsSnapshot {
    let user = prompts::load_user_prompts();
    SkillsAndPromptsSnapshot {
        config_path: prompts::prompts_config_path().map(|p| p.display().to_string()),
        skills: bundled_skills(),
        builtin_prompts: prompts::builtin_prompts(),
        overrides: user.overrides,
        custom_prompts: user.custom,
        available_facets: resources::facet_names()
            .iter()
            .map(|f| (*f).to_string())
            .collect(),
    }
}

fn validate_facets(facets: &[String]) -> Result<(), CommandError> {
    let valid = resources::facet_names();
    for facet in facets {
        if !valid.contains(&facet.as_str()) {
            return Err(CommandError::plain(format!(
                "Unknown MCP facet '{facet}'. Valid facets: {}",
                valid.join(", ")
            )));
        }
    }
    Ok(())
}

fn validate_custom_prompt_name(name: &str) -> Result<String, CommandError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(CommandError::plain("Prompt name cannot be empty."));
    }
    if trimmed.len() > 80
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    {
        return Err(CommandError::plain(format!(
            "Invalid prompt name '{trimmed}'. Use letters, digits, '_' or '-'."
        )));
    }
    if prompts::is_builtin_prompt(trimmed) {
        return Err(CommandError::plain(format!(
            "'{trimmed}' is a built-in prompt. Edit its override instead."
        )));
    }
    Ok(trimmed.to_string())
}

pub fn save_prompt_override(
    name: &str,
    mut override_def: PromptOverride,
) -> Result<SkillsAndPromptsSnapshot, CommandError> {
    let canonical = prompts::canonical_prompt_name(name.trim()).into_owned();
    if !prompts::is_builtin_prompt(&canonical) {
        return Err(CommandError::plain(format!(
            "'{name}' is not a built-in MCP prompt."
        )));
    }
    if let Some(ref facets) = override_def.facets {
        validate_facets(facets)?;
    }
    override_def.title = override_def
        .title
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    override_def.description = override_def
        .description
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    override_def.instructions = override_def
        .instructions
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut config = prompts::load_user_prompts();
    if override_def.is_empty() {
        config.overrides.remove(&canonical);
    } else {
        config.overrides.insert(canonical, override_def);
    }
    prompts::save_user_prompts(&config).map_err(CommandError::plain)?;
    Ok(list_skills_and_prompts())
}

pub fn reset_prompt_override(name: &str) -> Result<SkillsAndPromptsSnapshot, CommandError> {
    let canonical = prompts::canonical_prompt_name(name.trim()).into_owned();
    let mut config = prompts::load_user_prompts();
    config.overrides.remove(&canonical);
    prompts::save_user_prompts(&config).map_err(CommandError::plain)?;
    Ok(list_skills_and_prompts())
}

pub fn save_custom_prompt(
    mut prompt: CustomPromptDef,
) -> Result<SkillsAndPromptsSnapshot, CommandError> {
    let valid_name = validate_custom_prompt_name(&prompt.name)?;
    prompt.name = valid_name.clone();
    prompt.title = if prompt.title.trim().is_empty() {
        valid_name.clone()
    } else {
        prompt.title.trim().to_string()
    };
    prompt.description = prompt.description.trim().to_string();
    prompt.instructions = prompt.instructions.trim().to_string();
    if prompt.instructions.is_empty() {
        return Err(CommandError::plain("Prompt instructions cannot be empty."));
    }
    validate_facets(&prompt.facets)?;

    let mut config = prompts::load_user_prompts();
    if let Some(existing) = config.custom.iter_mut().find(|c| c.name == valid_name) {
        *existing = prompt;
    } else {
        config.custom.push(prompt);
    }
    prompts::save_user_prompts(&config).map_err(CommandError::plain)?;
    Ok(list_skills_and_prompts())
}

pub fn delete_custom_prompt(name: &str) -> Result<SkillsAndPromptsSnapshot, CommandError> {
    let trimmed = name.trim();
    let mut config = prompts::load_user_prompts();
    config.custom.retain(|c| c.name != trimmed);
    prompts::save_user_prompts(&config).map_err(CommandError::plain)?;
    Ok(list_skills_and_prompts())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::prompts::{CustomPromptArg, MCP_PROMPTS_CONFIG_ENV};
    use serde_json::json;

    #[test]
    fn bundled_skills_exposes_all_12_skills_and_prompt_overrides_flow_to_mcp() {
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("mcp-prompts.json");
        let _guard = crate::test_support::env::bind_env(&serial)
            .set(MCP_PROMPTS_CONFIG_ENV, cfg.to_str().unwrap());

        let initial = list_skills_and_prompts();
        assert_eq!(initial.skills.len(), 12);
        assert!(initial
            .skills
            .iter()
            .any(|s| s.antigravity_slug == "waylode-insights"));
        assert_eq!(initial.builtin_prompts.len(), 4);

        let before_fp = prompts::catalog_fingerprint();

        // Save override for waylode_preflight
        let after_ov = save_prompt_override(
            "waylode_preflight",
            PromptOverride {
                title: Some("Team Preflight".into()),
                description: Some("Check team conventions before editing.".into()),
                instructions: Some("Team rule: inspect {{repo_path}} carefully.".into()),
                facets: None,
            },
        )
        .unwrap();
        assert!(after_ov.overrides.contains_key("waylode_preflight"));
        let after_fp = prompts::catalog_fingerprint();
        assert_ne!(before_fp, after_fp);

        // Verify waylode-mcp prompts::list and prompts::get serve the override
        let listed = prompts::list();
        let preflight = listed
            .iter()
            .find(|p| p["name"] == "waylode_preflight")
            .unwrap();
        assert_eq!(preflight["title"], "Team Preflight");
        assert_eq!(
            preflight["description"],
            "Check team conventions before editing."
        );

        let resolved = prompts::get(
            "waylode_preflight",
            &json!({ "repo_path": "/tmp/demo-repo" }),
        )
        .unwrap();
        let text = resolved["messages"][0]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert_eq!(text, "Team rule: inspect /tmp/demo-repo carefully.");

        // Add custom prompt
        save_custom_prompt(CustomPromptDef {
            name: "team_release_check".into(),
            title: "Team Release Check".into(),
            description: "Verify release checklist".into(),
            instructions: "Check release readiness for {{repo_path}}.".into(),
            arguments: vec![CustomPromptArg {
                name: "repo_path".into(),
                description: "Repository path".into(),
                required: true,
            }],
            facets: vec!["context".into()],
        })
        .unwrap();
        assert!(prompts::names().contains(&"team_release_check".to_string()));

        // Reset override and delete custom prompt
        reset_prompt_override("waylode_preflight").unwrap();
        delete_custom_prompt("team_release_check").unwrap();
        assert!(!prompts::names().contains(&"team_release_check".to_string()));
        let reset_listed = prompts::list();
        let reset_preflight = reset_listed
            .iter()
            .find(|p| p["name"] == "waylode_preflight")
            .unwrap();
        assert_eq!(reset_preflight["title"], "Preflight before editing");
    }
}
