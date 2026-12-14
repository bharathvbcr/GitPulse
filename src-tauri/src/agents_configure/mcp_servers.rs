//! Unified MCP server inventory, write-plan preview, and atomic apply across
//! repository `.mcp.json` and home-directory host configs (`~/.claude.json`,
//! `~/.claude/mcp.json`, `~/.cursor/mcp.json`, `~/.codex/config.toml`, and
//! `<gemini_config>/mcp_config.json`).
//!
//! Every mutation is previewed first with repository changes and home-directory
//! changes reported in separate lists. Repository `.mcp.json` writes enforce
//! [`crate::repository_trust::require`].

use crate::ipc_error::CommandError;
use crate::repository_trust;
use crate::workbench::agy_plugin::resolve_antigravity_config_dir;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpHost {
    Repo,
    Claude,
    Cursor,
    Codex,
    Antigravity,
}

impl McpHost {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Repo => "repo",
            Self::Claude => "claude",
            Self::Cursor => "cursor",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    pub fn scope(self) -> McpScope {
        match self {
            Self::Repo => McpScope::Repository,
            Self::Claude | Self::Cursor | Self::Codex | Self::Antigravity => McpScope::Home,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpScope {
    Repository,
    Home,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedMcpServer {
    pub id: String,
    pub name: String,
    pub host: McpHost,
    pub scope: McpScope,
    pub config_path: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub enabled: bool,
    pub read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpInventory {
    pub repo_path: Option<String>,
    pub repo_trusted: bool,
    pub servers: Vec<ManagedMcpServer>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpServerMutation {
    Upsert {
        host: McpHost,
        name: String,
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default = "default_true")]
        enabled: bool,
        #[serde(default)]
        previous_name: Option<String>,
    },
    SetEnabled {
        host: McpHost,
        name: String,
        enabled: bool,
    },
    Remove {
        host: McpHost,
        name: String,
    },
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpPlannedChange {
    pub scope: McpScope,
    pub host: McpHost,
    pub path: String,
    pub action: String,
    pub summary: String,
    pub before_snippet: String,
    pub after_snippet: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpWritePlan {
    pub repo_changes: Vec<McpPlannedChange>,
    pub home_changes: Vec<McpPlannedChange>,
    pub requires_trust: bool,
    pub repo_trusted: bool,
}

#[derive(Debug, Clone)]
pub struct HostRoots {
    pub home: Option<PathBuf>,
    pub agy_home: Option<PathBuf>,
}

impl HostRoots {
    pub fn from_env() -> Self {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let agy_home = std::env::var_os("ANTIGRAVITY_HOME").map(PathBuf::from);
        Self { home, agy_home }
    }
}

fn target_config_path(
    host: McpHost,
    repo_path: Option<&str>,
    roots: &HostRoots,
) -> Result<PathBuf, CommandError> {
    match host {
        McpHost::Repo => {
            let repo = repo_path
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CommandError::plain("Select a repository to configure repository .mcp.json.")
                })?;
            Ok(Path::new(repo).join(".mcp.json"))
        }
        McpHost::Claude => {
            let home = roots
                .home
                .as_deref()
                .ok_or_else(|| CommandError::plain("Home directory is unavailable."))?;
            Ok(home.join(".claude.json"))
        }
        McpHost::Cursor => {
            let home = roots
                .home
                .as_deref()
                .ok_or_else(|| CommandError::plain("Home directory is unavailable."))?;
            Ok(home.join(".cursor/mcp.json"))
        }
        McpHost::Codex => {
            let home = roots
                .home
                .as_deref()
                .ok_or_else(|| CommandError::plain("Home directory is unavailable."))?;
            Ok(home.join(".codex/config.toml"))
        }
        McpHost::Antigravity => {
            let dir =
                resolve_antigravity_config_dir(roots.home.as_deref(), roots.agy_home.as_deref())
                    .map_err(CommandError::plain)?;
            Ok(dir.join("mcp_config.json"))
        }
    }
}

fn validate_server_name(name: &str) -> Result<String, CommandError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(CommandError::plain("Server name cannot be empty."));
    }
    if trimmed.len() > 128
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(CommandError::plain(format!(
            "Invalid MCP server name '{trimmed}'. Use letters, digits, '-', '_', or '.'."
        )));
    }
    Ok(trimmed.to_string())
}

fn read_text_bounded(path: &Path) -> Result<Option<String>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let meta = fs::metadata(path).map_err(|e| format!("failed to stat {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > MAX_CONFIG_BYTES {
        return Err(format!("{} exceeds 4 MiB size limit", path.display()));
    }
    fs::read_to_string(path)
        .map(Some)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))
}

fn parse_json_servers(
    path: &Path,
    host: McpHost,
    read_only: bool,
    out: &mut Vec<ManagedMcpServer>,
    warnings: &mut Vec<String>,
) {
    let raw = match read_text_bounded(path) {
        Ok(Some(text)) => text,
        Ok(None) => return,
        Err(msg) => {
            warnings.push(msg);
            return;
        }
    };
    let parsed: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            warnings.push(format!("Could not parse {}: {e}", path.display()));
            return;
        }
    };
    let Some(servers) = parsed.get("mcpServers").and_then(Value::as_object) else {
        return;
    };
    for (name, cfg) in servers {
        let Some(obj) = cfg.as_object() else { continue };
        let command = obj
            .get("command")
            .and_then(Value::as_str)
            .or_else(|| obj.get("url").and_then(Value::as_str))
            .unwrap_or_default()
            .to_string();
        if command.is_empty() {
            continue;
        }
        let args = obj
            .get("args")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let mut env = BTreeMap::new();
        if let Some(env_obj) = obj.get("env").and_then(Value::as_object) {
            for (k, v) in env_obj {
                if let Some(s) = v.as_str() {
                    env.insert(k.clone(), s.to_string());
                }
            }
        }
        let disabled = obj
            .get("disabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let enabled_flag = obj.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        let enabled = !disabled && enabled_flag;

        out.push(ManagedMcpServer {
            id: format!("{}:{}:{name}", host.as_str(), path.display()),
            name: name.clone(),
            host,
            scope: host.scope(),
            config_path: path.display().to_string(),
            command,
            args,
            env,
            enabled,
            read_only,
        });
    }
}

fn parse_toml_string(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        serde_json::from_str::<String>(trimmed).ok()
    } else if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        Some(trimmed[1..trimmed.len() - 1].to_string())
    } else {
        None
    }
}

fn parse_toml_string_array(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if let Ok(arr) = serde_json::from_str::<Vec<String>>(trimmed) {
        return arr;
    }
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or("");
    inner.split(',').filter_map(parse_toml_string).collect()
}

fn parse_codex_toml_servers(
    path: &Path,
    out: &mut Vec<ManagedMcpServer>,
    warnings: &mut Vec<String>,
) {
    let raw = match read_text_bounded(path) {
        Ok(Some(text)) => text,
        Ok(None) => return,
        Err(msg) => {
            warnings.push(msg);
            return;
        }
    };

    #[derive(Default)]
    struct Acc {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        enabled: bool,
    }

    let mut map: BTreeMap<String, Acc> = BTreeMap::new();
    let mut current: Option<(String, bool)> = None; // (name, is_env_table)

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let header = trimmed[1..trimmed.len() - 1].trim();
            if let Some(rest) = header.strip_prefix("mcp_servers.") {
                if let Some(name) = rest.strip_suffix(".env") {
                    let clean = name.trim().trim_matches('"').trim_matches('\'');
                    if !clean.is_empty() {
                        current = Some((clean.to_string(), true));
                        map.entry(clean.to_string()).or_insert_with(|| Acc {
                            enabled: true,
                            ..Default::default()
                        });
                        continue;
                    }
                } else if !rest.contains('.') {
                    let clean = rest.trim().trim_matches('"').trim_matches('\'');
                    if !clean.is_empty() {
                        current = Some((clean.to_string(), false));
                        map.entry(clean.to_string()).or_insert_with(|| Acc {
                            enabled: true,
                            ..Default::default()
                        });
                        continue;
                    }
                }
            }
            current = None;
            continue;
        }

        let Some((ref name, is_env)) = current else {
            continue;
        };
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim().trim_matches('"').trim_matches('\'');
        let val = v.trim();
        let entry = map.entry(name.clone()).or_insert_with(|| Acc {
            enabled: true,
            ..Default::default()
        });
        if is_env {
            if let Some(s) = parse_toml_string(val) {
                entry.env.insert(key.to_string(), s);
            }
        } else {
            match key {
                "command" => {
                    if let Some(s) = parse_toml_string(val) {
                        entry.command = s;
                    }
                }
                "args" => {
                    entry.args = parse_toml_string_array(val);
                }
                "enabled" => {
                    if val == "false" {
                        entry.enabled = false;
                    } else if val == "true" {
                        entry.enabled = true;
                    }
                }
                "disabled" if val == "true" => {
                    entry.enabled = false;
                }
                _ => {}
            }
        }
    }

    for (name, acc) in map {
        if acc.command.is_empty() {
            continue;
        }
        out.push(ManagedMcpServer {
            id: format!("codex:{}:{name}", path.display()),
            name,
            host: McpHost::Codex,
            scope: McpScope::Home,
            config_path: path.display().to_string(),
            command: acc.command,
            args: acc.args,
            env: acc.env,
            enabled: acc.enabled,
            read_only: false,
        });
    }
}

pub fn list_mcp_inventory_with_roots(repo_path: Option<&str>, roots: &HostRoots) -> McpInventory {
    let clean_repo = repo_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let repo_trusted = clean_repo
        .as_deref()
        .and_then(|p| repository_trust::inspect(p).ok())
        .is_some_and(|preview| preview.scope.runs_code());

    let mut servers = Vec::new();
    let mut warnings = Vec::new();

    if let Some(ref repo) = clean_repo {
        let repo_mcp = Path::new(repo).join(".mcp.json");
        parse_json_servers(
            &repo_mcp,
            McpHost::Repo,
            !repo_trusted,
            &mut servers,
            &mut warnings,
        );
    }

    if let Some(ref home) = roots.home {
        parse_json_servers(
            &home.join(".claude.json"),
            McpHost::Claude,
            false,
            &mut servers,
            &mut warnings,
        );
        let claude_mcp = home.join(".claude/mcp.json");
        if claude_mcp.is_file() {
            parse_json_servers(
                &claude_mcp,
                McpHost::Claude,
                false,
                &mut servers,
                &mut warnings,
            );
        }
        parse_json_servers(
            &home.join(".cursor/mcp.json"),
            McpHost::Cursor,
            false,
            &mut servers,
            &mut warnings,
        );
        parse_codex_toml_servers(
            &home.join(".codex/config.toml"),
            &mut servers,
            &mut warnings,
        );
    }

    if let Ok(agy_dir) =
        resolve_antigravity_config_dir(roots.home.as_deref(), roots.agy_home.as_deref())
    {
        parse_json_servers(
            &agy_dir.join("mcp_config.json"),
            McpHost::Antigravity,
            false,
            &mut servers,
            &mut warnings,
        );
    }

    McpInventory {
        repo_path: clean_repo,
        repo_trusted,
        servers,
        warnings,
    }
}

pub fn list_mcp_inventory(repo_path: Option<&str>) -> McpInventory {
    list_mcp_inventory_with_roots(repo_path, &HostRoots::from_env())
}

fn build_json_entry(
    command: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
    enabled: bool,
) -> Value {
    let mut obj = Map::new();
    obj.insert("command".to_string(), Value::String(command.to_string()));
    if !args.is_empty() {
        obj.insert(
            "args".to_string(),
            Value::Array(args.iter().map(|a| Value::String(a.clone())).collect()),
        );
    }
    if !env.is_empty() {
        let env_map: Map<String, Value> = env
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        obj.insert("env".to_string(), Value::Object(env_map));
    }
    if !enabled {
        obj.insert("disabled".to_string(), Value::Bool(true));
    }
    Value::Object(obj)
}

fn format_codex_toml_block(
    name: &str,
    command: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
    enabled: bool,
) -> String {
    let mut lines = Vec::new();
    lines.push(format!("[mcp_servers.{name}]"));
    lines.push(format!(
        "command = {}",
        serde_json::to_string(command).unwrap_or_else(|_| format!("\"{command}\""))
    ));
    let args_json = serde_json::to_string(args).unwrap_or_else(|_| "[]".to_string());
    lines.push(format!("args = {args_json}"));
    if !enabled {
        lines.push("enabled = false".to_string());
    }
    if !env.is_empty() {
        lines.push(String::new());
        lines.push(format!("[mcp_servers.{name}.env]"));
        for (k, v) in env {
            let v_json = serde_json::to_string(v).unwrap_or_else(|_| format!("\"{v}\""));
            lines.push(format!("{k} = {v_json}"));
        }
    }
    lines.join("\n")
}

/// Removes `[mcp_servers.<name>]` and `[mcp_servers.<name>.env]` sections from a
/// TOML document while preserving all other sections and comments.
fn strip_codex_server_section(raw: &str, name: &str) -> (String, String) {
    let target_main = format!("[mcp_servers.{name}]");
    let target_main_quoted = format!("[mcp_servers.\"{name}\"]");
    let target_env = format!("[mcp_servers.{name}.env]");
    let target_env_quoted = format!("[mcp_servers.\"{name}\".env]");

    let mut kept = Vec::new();
    let mut removed = Vec::new();
    let mut skipping = false;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            skipping = trimmed == target_main
                || trimmed == target_main_quoted
                || trimmed == target_env
                || trimmed == target_env_quoted;
        }
        if skipping {
            removed.push(line);
        } else {
            kept.push(line);
        }
    }

    let kept_text = kept.join("\n").trim_end().to_string();
    let removed_text = removed.join("\n").trim().to_string();
    (kept_text, removed_text)
}

fn compute_target_update(
    path: &Path,
    host: McpHost,
    mutation: &McpServerMutation,
) -> Result<(McpPlannedChange, String), CommandError> {
    let existing_raw = read_text_bounded(path)
        .map_err(CommandError::plain)?
        .unwrap_or_default();
    let file_existed = path.exists();

    if host == McpHost::Codex {
        let (name, next_block, action, summary, prev_name) = match mutation {
            McpServerMutation::Upsert {
                name,
                command,
                args,
                env,
                enabled,
                previous_name,
                ..
            } => {
                let valid = validate_server_name(name)?;
                if command.trim().is_empty() {
                    return Err(CommandError::plain("Command cannot be empty."));
                }
                let block = format_codex_toml_block(&valid, command.trim(), args, env, *enabled);
                let action = if file_existed { "update" } else { "create" };
                (
                    valid.clone(),
                    Some(block),
                    action.to_string(),
                    format!("Configure MCP server '{valid}' in {}", path.display()),
                    previous_name.clone(),
                )
            }
            McpServerMutation::SetEnabled { name, enabled, .. } => {
                let valid = validate_server_name(name)?;
                let mut inv = Vec::new();
                let mut warns = Vec::new();
                parse_codex_toml_servers(path, &mut inv, &mut warns);
                let existing = inv.into_iter().find(|s| s.name == valid).ok_or_else(|| {
                    CommandError::plain(format!(
                        "MCP server '{valid}' was not found in Codex config."
                    ))
                })?;
                let block = format_codex_toml_block(
                    &valid,
                    &existing.command,
                    &existing.args,
                    &existing.env,
                    *enabled,
                );
                let verb = if *enabled { "Enable" } else { "Disable" };
                (
                    valid.clone(),
                    Some(block),
                    "update".to_string(),
                    format!("{verb} MCP server '{valid}' in {}", path.display()),
                    None,
                )
            }
            McpServerMutation::Remove { name, .. } => {
                let valid = validate_server_name(name)?;
                (
                    valid.clone(),
                    None,
                    "remove".to_string(),
                    format!("Remove MCP server '{valid}' from {}", path.display()),
                    None,
                )
            }
        };

        let (mut kept, mut before_snippet) = strip_codex_server_section(&existing_raw, &name);
        if let Some(prev) = prev_name.as_deref().filter(|p| !p.is_empty() && *p != name) {
            let (k2, b2) = strip_codex_server_section(&kept, prev);
            kept = k2;
            if before_snippet.is_empty() {
                before_snippet = b2;
            }
        }
        let after_snippet = next_block.clone().unwrap_or_default();
        let mut final_text = kept;
        if let Some(block) = next_block {
            if !final_text.is_empty() {
                final_text.push_str("\n\n");
            }
            final_text.push_str(&block);
        }
        if !final_text.is_empty() {
            final_text.push('\n');
        }

        let change = McpPlannedChange {
            scope: host.scope(),
            host,
            path: path.display().to_string(),
            action,
            summary,
            before_snippet,
            after_snippet,
        };
        return Ok((change, final_text));
    }

    // JSON host config (.mcp.json, ~/.claude.json, ~/.cursor/mcp.json, mcp_config.json)
    let mut root: Value = if existing_raw.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(&existing_raw).map_err(|e| {
            CommandError::plain(format!("Cannot parse {} as JSON: {e}", path.display()))
        })?
    };
    let root_obj = root.as_object_mut().ok_or_else(|| {
        CommandError::plain(format!("{} must contain a JSON object", path.display()))
    })?;
    if !root_obj.contains_key("mcpServers") {
        root_obj.insert("mcpServers".to_string(), Value::Object(Map::new()));
    }
    let servers_obj = root_obj
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            CommandError::plain(format!(
                "mcpServers in {} is not a JSON object",
                path.display()
            ))
        })?;

    let (action, summary, before_snippet, after_snippet) = match mutation {
        McpServerMutation::Upsert {
            name,
            command,
            args,
            env,
            enabled,
            previous_name,
            ..
        } => {
            let valid = validate_server_name(name)?;
            if command.trim().is_empty() {
                return Err(CommandError::plain("Command cannot be empty."));
            }
            let prev_key = previous_name
                .as_deref()
                .filter(|p| !p.is_empty() && *p != valid);
            let before_val = prev_key
                .and_then(|k| servers_obj.remove(k))
                .or_else(|| servers_obj.get(&valid).cloned());
            let before = before_val
                .map(|v| serde_json::to_string_pretty(&json!({ &valid: v })).unwrap_or_default())
                .unwrap_or_default();
            let entry = build_json_entry(command.trim(), args, env, *enabled);
            let after =
                serde_json::to_string_pretty(&json!({ &valid: &entry })).unwrap_or_default();
            servers_obj.insert(valid.clone(), entry);
            let act = if file_existed { "update" } else { "create" };
            (
                act.to_string(),
                format!("Configure MCP server '{valid}' in {}", path.display()),
                before,
                after,
            )
        }
        McpServerMutation::SetEnabled { name, enabled, .. } => {
            let valid = validate_server_name(name)?;
            let existing = servers_obj
                .get_mut(&valid)
                .and_then(Value::as_object_mut)
                .ok_or_else(|| {
                    CommandError::plain(format!(
                        "MCP server '{valid}' not found in {}",
                        path.display()
                    ))
                })?;
            let before =
                serde_json::to_string_pretty(&json!({ &valid: &existing })).unwrap_or_default();
            if *enabled {
                existing.remove("disabled");
                existing.remove("enabled");
            } else {
                existing.insert("disabled".to_string(), Value::Bool(true));
            }
            let after =
                serde_json::to_string_pretty(&json!({ &valid: &existing })).unwrap_or_default();
            let verb = if *enabled { "Enable" } else { "Disable" };
            (
                "update".to_string(),
                format!("{verb} MCP server '{valid}' in {}", path.display()),
                before,
                after,
            )
        }
        McpServerMutation::Remove { name, .. } => {
            let valid = validate_server_name(name)?;
            let removed = servers_obj.remove(&valid);
            let before = removed
                .map(|v| serde_json::to_string_pretty(&json!({ &valid: v })).unwrap_or_default())
                .unwrap_or_default();
            (
                "remove".to_string(),
                format!("Remove MCP server '{valid}' from {}", path.display()),
                before,
                String::new(),
            )
        }
    };

    let mut final_text = serde_json::to_string_pretty(&root)
        .map_err(|e| CommandError::plain(format!("Failed to serialize JSON: {e}")))?;
    final_text.push('\n');

    let change = McpPlannedChange {
        scope: host.scope(),
        host,
        path: path.display().to_string(),
        action,
        summary,
        before_snippet,
        after_snippet,
    };
    Ok((change, final_text))
}

fn mutation_host(mutation: &McpServerMutation) -> McpHost {
    match mutation {
        McpServerMutation::Upsert { host, .. }
        | McpServerMutation::SetEnabled { host, .. }
        | McpServerMutation::Remove { host, .. } => *host,
    }
}

pub fn preview_mcp_mutation_with_roots(
    repo_path: Option<&str>,
    mutation: &McpServerMutation,
    roots: &HostRoots,
) -> Result<McpWritePlan, CommandError> {
    let host = mutation_host(mutation);
    let path = target_config_path(host, repo_path, roots)?;
    let (change, _final_text) = compute_target_update(&path, host, mutation)?;
    let repo_trusted = repo_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|p| repository_trust::inspect(p).ok())
        .is_some_and(|preview| preview.scope.runs_code());

    let mut repo_changes = Vec::new();
    let mut home_changes = Vec::new();
    let requires_trust = host.scope() == McpScope::Repository;
    match host.scope() {
        McpScope::Repository => repo_changes.push(change),
        McpScope::Home => home_changes.push(change),
    }

    Ok(McpWritePlan {
        repo_changes,
        home_changes,
        requires_trust,
        repo_trusted,
    })
}

pub fn preview_mcp_mutation(
    repo_path: Option<&str>,
    mutation: &McpServerMutation,
) -> Result<McpWritePlan, CommandError> {
    preview_mcp_mutation_with_roots(repo_path, mutation, &HostRoots::from_env())
}

pub fn apply_mcp_mutation_with_roots(
    repo_path: Option<&str>,
    mutation: &McpServerMutation,
    roots: &HostRoots,
) -> Result<McpInventory, CommandError> {
    let host = mutation_host(mutation);
    if host.scope() == McpScope::Repository {
        let repo = repo_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| CommandError::plain("Repository path is required for .mcp.json."))?;
        repository_trust::require(Path::new(repo))?;
    }

    let path = target_config_path(host, repo_path, roots)?;
    let (_change, final_text) = compute_target_update(&path, host, mutation)?;

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            CommandError::plain(format!(
                "Failed to create directory {}: {e}",
                parent.display()
            ))
        })?;
    }
    devmap_query::write_atomic(&path, final_text.as_bytes()).map_err(|e| {
        CommandError::plain(format!(
            "Failed to write {} atomically: {e}",
            path.display()
        ))
    })?;

    Ok(list_mcp_inventory_with_roots(repo_path, roots))
}

pub fn apply_mcp_mutation(
    repo_path: Option<&str>,
    mutation: &McpServerMutation,
) -> Result<McpInventory, CommandError> {
    apply_mcp_mutation_with_roots(repo_path, mutation, &HostRoots::from_env())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_separates_repo_and_home_changes_and_applies_home_configs() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();

        let roots = HostRoots {
            home: Some(home.clone()),
            agy_home: None,
        };

        // 1. Preview repository write -> lands in repo_changes, requires_trust = true
        let repo_mut = McpServerMutation::Upsert {
            host: McpHost::Repo,
            name: "custom-db".into(),
            command: "npx".into(),
            args: vec!["-y".into(), "mcp-db".into()],
            env: BTreeMap::new(),
            enabled: true,
            previous_name: None,
        };
        let repo_plan =
            preview_mcp_mutation_with_roots(Some(repo.to_str().unwrap()), &repo_mut, &roots)
                .unwrap();
        assert_eq!(repo_plan.repo_changes.len(), 1);
        assert!(repo_plan.home_changes.is_empty());
        assert!(repo_plan.requires_trust);
        assert!(!repo_plan.repo_trusted);

        // Untrusted repo apply must be blocked
        let err = apply_mcp_mutation_with_roots(Some(repo.to_str().unwrap()), &repo_mut, &roots)
            .expect_err("untrusted .mcp.json write must fail");
        assert!(err.to_string().contains(repository_trust::REQUIRED));

        // 2. Preview + apply Cursor JSON home config
        let cursor_mut = McpServerMutation::Upsert {
            host: McpHost::Cursor,
            name: "docs".into(),
            command: "uvx".into(),
            args: vec!["mcp-docs".into()],
            env: BTreeMap::from([("API_MODE".into(), "local".into())]),
            enabled: true,
            previous_name: None,
        };
        let cursor_plan = preview_mcp_mutation_with_roots(None, &cursor_mut, &roots).unwrap();
        assert!(cursor_plan.repo_changes.is_empty());
        assert_eq!(cursor_plan.home_changes.len(), 1);
        assert!(!cursor_plan.requires_trust);

        let inv = apply_mcp_mutation_with_roots(None, &cursor_mut, &roots).unwrap();
        assert!(inv
            .servers
            .iter()
            .any(|s| s.host == McpHost::Cursor && s.name == "docs" && s.enabled));

        // Toggle disabled
        let inv2 = apply_mcp_mutation_with_roots(
            None,
            &McpServerMutation::SetEnabled {
                host: McpHost::Cursor,
                name: "docs".into(),
                enabled: false,
            },
            &roots,
        )
        .unwrap();
        assert!(inv2
            .servers
            .iter()
            .any(|s| s.host == McpHost::Cursor && s.name == "docs" && !s.enabled));

        // 3. Codex TOML round-trip preserving unrelated keys
        fs::create_dir_all(home.join(".codex")).unwrap();
        fs::write(
            home.join(".codex/config.toml"),
            "model = \"gpt-5\"\n\n[profiles.fast]\napproval_policy = \"on-request\"\n",
        )
        .unwrap();
        let codex_mut = McpServerMutation::Upsert {
            host: McpHost::Codex,
            name: "waylode_custom".into(),
            command: "/usr/local/bin/my-mcp".into(),
            args: vec!["--stdio".into()],
            env: BTreeMap::new(),
            enabled: true,
            previous_name: None,
        };
        let inv3 = apply_mcp_mutation_with_roots(None, &codex_mut, &roots).unwrap();
        assert!(inv3
            .servers
            .iter()
            .any(|s| s.host == McpHost::Codex && s.name == "waylode_custom"));
        let toml_text = fs::read_to_string(home.join(".codex/config.toml")).unwrap();
        assert!(toml_text.contains("model = \"gpt-5\""));
        assert!(toml_text.contains("[profiles.fast]"));

        // Remove from Codex
        let inv4 = apply_mcp_mutation_with_roots(
            None,
            &McpServerMutation::Remove {
                host: McpHost::Codex,
                name: "waylode_custom".into(),
            },
            &roots,
        )
        .unwrap();
        assert!(!inv4
            .servers
            .iter()
            .any(|s| s.host == McpHost::Codex && s.name == "waylode_custom"));
    }
}
