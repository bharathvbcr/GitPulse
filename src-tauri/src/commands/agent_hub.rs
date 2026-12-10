use super::off_thread;
use crate::ipc_error::{CommandError, IpcError};
use crate::mcp::prompts::{builtin_prompts, BuiltinPromptInfo};
use crate::tool_config::{
    mcp_family_settings, set_mcp_family_settings, set_turn_checkpoint_settings,
    set_user_mcp_prompts, turn_checkpoint_settings, user_mcp_prompts, McpFamilySettings,
    TurnCheckpointSettings, UserMcpPrompt,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentRuleFile {
    pub rel_path: String,
    pub exists: bool,
    pub content: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpServerEntry {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpServersConfig {
    pub path: String,
    pub exists: bool,
    pub servers: Vec<McpServerEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpPromptsView {
    pub builtins: Vec<BuiltinPromptInfo>,
    pub custom: Vec<UserMcpPrompt>,
}

fn validate_repo_dir(repo_path: &str) -> Result<PathBuf, CommandError> {
    let trimmed = repo_path.trim();
    if trimmed.is_empty() {
        return Err(CommandError::plain("Repository path is required."));
    }
    let canonical = fs::canonicalize(trimmed)
        .map_err(|e| CommandError::plain(format!("Cannot access repository {trimmed:?}: {e}")))?;
    if !canonical.is_dir() {
        return Err(CommandError::plain(format!(
            "Repository path {trimmed:?} is not a directory."
        )));
    }
    Ok(canonical)
}

pub(crate) fn validate_rule_rel_path(rel_path: &str) -> Result<String, CommandError> {
    let normalized = rel_path.trim().replace('\\', "/");
    if normalized == "CLAUDE.md" || normalized == "AGENTS.md" {
        return Ok(normalized);
    }
    if let Some(file_name) = normalized.strip_prefix(".cursor/rules/") {
        if !file_name.is_empty()
            && file_name.ends_with(".mdc")
            && !file_name.contains('/')
            && !file_name.contains("..")
            && !file_name.contains('\0')
            && file_name != ".mdc"
            && file_name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
        {
            return Ok(format!(".cursor/rules/{file_name}"));
        }
    }
    Err(CommandError::plain(format!(
        "Rule path {rel_path:?} must be CLAUDE.md, AGENTS.md, or .cursor/rules/<name>.mdc."
    )))
}

fn read_rule_entry(repo_root: &Path, rel_path: &str) -> Result<AgentRuleFile, CommandError> {
    let full = repo_root.join(rel_path);
    if !full.exists() {
        return Ok(AgentRuleFile {
            rel_path: rel_path.to_string(),
            exists: false,
            content: String::new(),
            size_bytes: 0,
        });
    }
    let bytes = fs::read(&full)
        .map_err(|e| CommandError::plain(format!("Failed to read {rel_path}: {e}")))?;
    let size_bytes = bytes.len() as u64;
    let content = String::from_utf8(bytes)
        .map_err(|_| CommandError::plain(format!("{rel_path} is not valid UTF-8.")))?;
    Ok(AgentRuleFile {
        rel_path: rel_path.to_string(),
        exists: true,
        content,
        size_bytes,
    })
}

pub(crate) fn list_agent_rules_in(repo_path: &str) -> Result<Vec<AgentRuleFile>, CommandError> {
    let root = validate_repo_dir(repo_path)?;
    let mut files = vec![
        read_rule_entry(&root, "CLAUDE.md")?,
        read_rule_entry(&root, "AGENTS.md")?,
    ];
    let cursor_dir = root.join(".cursor").join("rules");
    if cursor_dir.is_dir() {
        let mut mdc_names: Vec<String> = Vec::new();
        let entries = fs::read_dir(&cursor_dir).map_err(|e| {
            CommandError::plain(format!("Failed to list .cursor/rules directory: {e}"))
        })?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if name.ends_with(".mdc") {
                        mdc_names.push(format!(".cursor/rules/{name}"));
                    }
                }
            }
        }
        mdc_names.sort();
        for rel in mdc_names {
            files.push(read_rule_entry(&root, &rel)?);
        }
    }
    Ok(files)
}

pub(crate) fn save_agent_rule_in(
    repo_path: &str,
    rel_path: &str,
    content: &str,
) -> Result<AgentRuleFile, CommandError> {
    let root = validate_repo_dir(repo_path)?;
    let safe_rel = validate_rule_rel_path(rel_path)?;
    let target = root.join(&safe_rel);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            CommandError::plain(format!("Failed to create directory for {safe_rel}: {e}"))
        })?;
        let canonical_parent = fs::canonicalize(parent)
            .map_err(|e| CommandError::plain(format!("Failed to resolve parent directory: {e}")))?;
        if !canonical_parent.starts_with(&root) {
            return Err(CommandError::plain(
                "Refusing to write rule file outside repository root.",
            ));
        }
    }
    if target.exists() {
        let canonical_target = fs::canonicalize(&target)
            .map_err(|e| CommandError::plain(format!("Failed to resolve {safe_rel}: {e}")))?;
        if !canonical_target.starts_with(&root) {
            return Err(CommandError::plain(
                "Refusing to follow symlink outside repository root.",
            ));
        }
    }
    fs::write(&target, content.as_bytes())
        .map_err(|e| CommandError::plain(format!("Failed to write {safe_rel}: {e}")))?;
    read_rule_entry(&root, &safe_rel)
}

pub(crate) fn list_mcp_servers_in(repo_path: &str) -> Result<McpServersConfig, CommandError> {
    let root = validate_repo_dir(repo_path)?;
    let target = root.join(".mcp.json");
    let path_str = target.to_string_lossy().to_string();
    if !target.exists() {
        return Ok(McpServersConfig {
            path: path_str,
            exists: false,
            servers: Vec::new(),
        });
    }
    let raw = fs::read_to_string(&target)
        .map_err(|e| CommandError::plain(format!("Failed to read .mcp.json: {e}")))?;
    let parsed: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| CommandError::plain(format!(".mcp.json is not valid JSON: {e}")))?;
    let mut servers = Vec::new();
    if let Some(map) = parsed.get("mcpServers").and_then(|v| v.as_object()) {
        for (name, val) in map {
            let Some(obj) = val.as_object() else {
                continue;
            };
            let command = obj
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let args = obj
                .get("args")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let env = obj
                .get("env")
                .and_then(|v| v.as_object())
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            servers.push(McpServerEntry {
                name: name.clone(),
                command,
                args,
                env,
            });
        }
    }
    servers.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(McpServersConfig {
        path: path_str,
        exists: true,
        servers,
    })
}

pub(crate) fn save_mcp_servers_in(
    repo_path: &str,
    servers: Vec<McpServerEntry>,
) -> Result<McpServersConfig, CommandError> {
    let root = validate_repo_dir(repo_path)?;
    let target = root.join(".mcp.json");
    if target.exists() {
        let canonical = fs::canonicalize(&target)
            .map_err(|e| CommandError::plain(format!("Failed to resolve .mcp.json: {e}")))?;
        if !canonical.starts_with(&root) {
            return Err(CommandError::plain(
                "Refusing to follow .mcp.json symlink outside repository root.",
            ));
        }
    }

    let mut root_obj = if target.exists() {
        let raw = fs::read_to_string(&target)
            .map_err(|e| CommandError::plain(format!("Failed to read .mcp.json: {e}")))?;
        match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(serde_json::Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        }
    } else {
        serde_json::Map::new()
    };

    let mut servers_map = serde_json::Map::new();
    let mut seen = std::collections::HashSet::new();
    for entry in servers {
        let name = entry.name.trim().to_string();
        if name.is_empty() {
            return Err(CommandError::plain("MCP server name cannot be empty."));
        }
        if !seen.insert(name.clone()) {
            return Err(CommandError::plain(format!(
                "Duplicate MCP server name {name:?}."
            )));
        }
        let command = entry.command.trim().to_string();
        if command.is_empty() {
            return Err(CommandError::plain(format!(
                "MCP server {name:?} requires a command."
            )));
        }
        let mut obj = serde_json::Map::new();
        obj.insert("command".to_string(), serde_json::Value::String(command));
        obj.insert(
            "args".to_string(),
            serde_json::Value::Array(
                entry
                    .args
                    .into_iter()
                    .map(serde_json::Value::String)
                    .collect(),
            ),
        );
        if !entry.env.is_empty() {
            let env_obj: serde_json::Map<String, serde_json::Value> = entry
                .env
                .into_iter()
                .filter(|(k, _)| !k.trim().is_empty())
                .map(|(k, v)| (k.trim().to_string(), serde_json::Value::String(v)))
                .collect();
            if !env_obj.is_empty() {
                obj.insert("env".to_string(), serde_json::Value::Object(env_obj));
            }
        }
        servers_map.insert(name, serde_json::Value::Object(obj));
    }

    root_obj.insert(
        "mcpServers".to_string(),
        serde_json::Value::Object(servers_map),
    );
    let mut rendered = serde_json::to_string_pretty(&serde_json::Value::Object(root_obj))
        .map_err(|e| CommandError::plain(format!("Failed to serialize .mcp.json: {e}")))?;
    rendered.push('\n');
    fs::write(&target, rendered.as_bytes())
        .map_err(|e| CommandError::plain(format!("Failed to write .mcp.json: {e}")))?;
    list_mcp_servers_in(repo_path)
}

#[tauri::command(async)]
pub async fn cmd_turn_checkpoint_settings() -> Result<TurnCheckpointSettings, IpcError> {
    off_thread(|| Ok(turn_checkpoint_settings())).await
}

#[tauri::command(async)]
pub async fn cmd_turn_checkpoint_settings_save(
    settings: TurnCheckpointSettings,
) -> Result<TurnCheckpointSettings, IpcError> {
    off_thread(move || {
        set_turn_checkpoint_settings(settings).map_err(CommandError::plain)?;
        Ok(turn_checkpoint_settings())
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_mcp_family_settings() -> Result<McpFamilySettings, IpcError> {
    off_thread(|| Ok(mcp_family_settings())).await
}

#[tauri::command(async)]
pub async fn cmd_mcp_family_settings_save(
    settings: McpFamilySettings,
) -> Result<McpFamilySettings, IpcError> {
    off_thread(move || {
        set_mcp_family_settings(settings).map_err(CommandError::plain)?;
        Ok(mcp_family_settings())
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_agent_rules_list(repo_path: String) -> Result<Vec<AgentRuleFile>, IpcError> {
    off_thread(move || list_agent_rules_in(&repo_path)).await
}

#[tauri::command(async)]
pub async fn cmd_agent_rules_save(
    repo_path: String,
    rel_path: String,
    content: String,
) -> Result<AgentRuleFile, IpcError> {
    super::payload::check_content("rule content", &content, super::payload::MAX_CONTENT_BYTES)
        .map_err(|e| IpcError::from(e.to_string()))?;
    off_thread(move || save_agent_rule_in(&repo_path, &rel_path, &content)).await
}

#[tauri::command(async)]
pub async fn cmd_mcp_servers_list(repo_path: String) -> Result<McpServersConfig, IpcError> {
    off_thread(move || list_mcp_servers_in(&repo_path)).await
}

#[tauri::command(async)]
pub async fn cmd_mcp_servers_save(
    repo_path: String,
    servers: Vec<McpServerEntry>,
) -> Result<McpServersConfig, IpcError> {
    off_thread(move || save_mcp_servers_in(&repo_path, servers)).await
}

#[tauri::command(async)]
pub async fn cmd_mcp_prompts_list() -> Result<McpPromptsView, IpcError> {
    off_thread(|| {
        Ok(McpPromptsView {
            builtins: builtin_prompts(),
            custom: user_mcp_prompts(),
        })
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_mcp_prompts_save(prompts: Vec<UserMcpPrompt>) -> Result<McpPromptsView, IpcError> {
    off_thread(move || {
        let custom = set_user_mcp_prompts(prompts).map_err(CommandError::plain)?;
        Ok(McpPromptsView {
            builtins: builtin_prompts(),
            custom,
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_path_validation_allows_only_known_rule_files() {
        assert_eq!(validate_rule_rel_path("CLAUDE.md").unwrap(), "CLAUDE.md");
        assert_eq!(validate_rule_rel_path("AGENTS.md").unwrap(), "AGENTS.md");
        assert_eq!(
            validate_rule_rel_path(".cursor/rules/team.mdc").unwrap(),
            ".cursor/rules/team.mdc"
        );
        assert!(validate_rule_rel_path("../CLAUDE.md").is_err());
        assert!(validate_rule_rel_path(".cursor/rules/../evil.mdc").is_err());
        assert!(validate_rule_rel_path(".cursor/rules/sub/a.mdc").is_err());
        assert!(validate_rule_rel_path("README.md").is_err());
    }

    #[test]
    fn agent_rules_list_and_save_round_trip() {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = dir.path().to_str().unwrap();

        let initial = list_agent_rules_in(repo).unwrap();
        assert_eq!(initial.len(), 2);
        assert!(!initial[0].exists);
        assert!(!initial[1].exists);

        let saved = save_agent_rule_in(repo, "CLAUDE.md", "# Project rules\n").unwrap();
        assert!(saved.exists);
        assert_eq!(saved.content, "# Project rules\n");

        let saved_mdc = save_agent_rule_in(
            repo,
            ".cursor/rules/custom.mdc",
            "---\nalwaysApply: true\n---\n",
        )
        .unwrap();
        assert!(saved_mdc.exists);

        let listed = list_agent_rules_in(repo).unwrap();
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[2].rel_path, ".cursor/rules/custom.mdc");
    }

    #[test]
    fn mcp_servers_read_write_preserves_other_top_level_keys() {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = dir.path().to_str().unwrap();
        fs::write(
            dir.path().join(".mcp.json"),
            r#"{ "version": 1, "mcpServers": {} }"#,
        )
        .unwrap();

        let saved = save_mcp_servers_in(
            repo,
            vec![McpServerEntry {
                name: "filesystem".into(),
                command: "npx".into(),
                args: vec![
                    "-y".into(),
                    "@modelcontextprotocol/server-filesystem".into(),
                ],
                env: BTreeMap::from([("ROOT".into(), "/tmp".into())]),
            }],
        )
        .unwrap();
        assert!(saved.exists);
        assert_eq!(saved.servers.len(), 1);
        assert_eq!(saved.servers[0].name, "filesystem");

        let raw: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join(".mcp.json")).unwrap())
                .unwrap();
        assert_eq!(raw["version"], 1);
        assert_eq!(raw["mcpServers"]["filesystem"]["command"], "npx");
    }
}
