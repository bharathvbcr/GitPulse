//! Host configuration synchronization engine and project rule-file manager.
//!
//! Reads external agent host configs discovered alongside [`super::importers`],
//! compares them against Waylode's canonical MCP definition, produces unified
//! diffs, creates timestamped backups before mutating any existing file, and
//! writes updates atomically via sibling temp-file rename.

use crate::ipc_error::{CommandError, IpcError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::importers::{
    preview_workspace_imports_with_roots, ImportSourceFilter, ImportedMcpEntry,
};

const BACKUP_MARKER: &str = ".waylode-backup-";
const MAX_RULE_FILE_BYTES: usize = 2 * 1024 * 1024;
const MAX_HOST_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostSyncStatus {
    InSync,
    Drifted,
    Missing,
    Unreadable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostSyncTarget {
    pub id: String,
    pub host: String,
    pub label: String,
    pub path: String,
    pub scope: String,
    pub exists: bool,
    pub status: HostSyncStatus,
    pub detail: String,
    pub unified_diff: String,
    pub current_content: String,
    pub proposed_content: String,
    pub backups: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostSyncReport {
    pub canonical_binary: String,
    pub canonical_server_name: String,
    pub targets: Vec<HostSyncTarget>,
    pub discovered_mcps: Vec<ImportedMcpEntry>,
    pub warnings: Vec<String>,
    pub drifted_count: usize,
    pub in_sync_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostSyncApplyReceipt {
    pub id: String,
    pub path: String,
    pub applied: bool,
    pub backup_path: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostSyncApplyResult {
    pub receipts: Vec<HostSyncApplyReceipt>,
    pub report: HostSyncReport,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleFileEntry {
    pub rel_path: String,
    pub label: String,
    pub host_hint: String,
    pub exists: bool,
    pub protected: bool,
    pub devmap_managed: bool,
    pub size_bytes: u64,
    pub backups: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleFileContent {
    pub rel_path: String,
    pub exists: bool,
    pub protected: bool,
    pub devmap_managed: bool,
    pub content: String,
    pub backups: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleFileSaveResult {
    pub rel_path: String,
    pub backup_path: Option<String>,
    pub unified_diff: String,
    pub backups: Vec<String>,
}

// ---------------------------------------------------------------------------
// Unified diff & atomic file helpers
// ---------------------------------------------------------------------------

/// Computes a standard unified diff between `before` and `after`.
pub fn unified_diff(label: &str, before: &str, after: &str) -> String {
    if before == after {
        return String::new();
    }
    let old_lines: Vec<&str> = before.lines().collect();
    let new_lines: Vec<&str> = after.lines().collect();

    // LCS-based diff for clean, accurate hunks.
    let n = old_lines.len();
    let m = new_lines.len();
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            if old_lines[i] == new_lines[j] {
                dp[i][j] = dp[i + 1][j + 1] + 1;
            } else {
                dp[i][j] = dp[i + 1][j].max(dp[i][j + 1]);
            }
        }
    }

    #[derive(Clone, Copy)]
    enum Op<'a> {
        Equal(&'a str),
        Delete(&'a str),
        Insert(&'a str),
    }

    let mut ops = Vec::with_capacity(n + m);
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if old_lines[i] == new_lines[j] {
            ops.push(Op::Equal(old_lines[i]));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            ops.push(Op::Delete(old_lines[i]));
            i += 1;
        } else {
            ops.push(Op::Insert(new_lines[j]));
            j += 1;
        }
    }
    while i < n {
        ops.push(Op::Delete(old_lines[i]));
        i += 1;
    }
    while j < m {
        ops.push(Op::Insert(new_lines[j]));
        j += 1;
    }

    let mut out = String::new();
    out.push_str(&format!("--- a/{label}\n"));
    out.push_str(&format!("+++ b/{label}\n"));
    out.push_str(&format!("@@ -1,{n} +1,{m} @@\n"));
    for op in ops {
        match op {
            Op::Equal(line) => {
                out.push(' ');
                out.push_str(line);
                out.push('\n');
            }
            Op::Delete(line) => {
                out.push('-');
                out.push_str(line);
                out.push('\n');
            }
            Op::Insert(line) => {
                out.push('+');
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out
}

fn backup_stamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_millis())
        .unwrap_or(0);
    format!("{secs}-{millis:03}")
}

fn list_backups_for(path: &Path) -> Vec<String> {
    let Some(parent) = path.parent() else {
        return Vec::new();
    };
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return Vec::new();
    };
    let prefix = format!("{file_name}{BACKUP_MARKER}");
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut found: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name_str = name.to_str()?;
            if name_str.starts_with(&prefix) && entry.path().is_file() {
                Some(entry.path().to_string_lossy().into_owned())
            } else {
                None
            }
        })
        .collect();
    found.sort();
    found.reverse();
    found.truncate(10);
    found
}

fn create_timestamped_backup(path: &Path) -> Result<Option<PathBuf>, String> {
    if !path.is_file() {
        return Ok(None);
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid target filename: {}", path.display()))?;
    let parent = path
        .parent()
        .ok_or_else(|| format!("target has no parent directory: {}", path.display()))?;
    let backup_path = parent.join(format!("{file_name}{BACKUP_MARKER}{}", backup_stamp()));
    fs::copy(path, &backup_path)
        .map_err(|e| format!("failed to create backup {}: {e}", backup_path.display()))?;
    Ok(Some(backup_path))
}

fn atomic_write(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory {}: {e}", parent.display()))?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let tmp_name = format!(
        ".{file_name}.waylode-tmp-{}-{}",
        std::process::id(),
        backup_stamp()
    );
    let tmp_path = path
        .parent()
        .map(|p| p.join(&tmp_name))
        .unwrap_or_else(|| PathBuf::from(&tmp_name));

    fs::write(&tmp_path, content.as_bytes())
        .map_err(|e| format!("failed to write temp file {}: {e}", tmp_path.display()))?;
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to replace {}: {err}", path.display()));
    }
    Ok(())
}

fn verify_backup_for(target: &Path, backup: &Path) -> Result<(), String> {
    let target_parent = target
        .parent()
        .ok_or_else(|| "target path has no parent directory".to_string())?;
    let backup_parent = backup
        .parent()
        .ok_or_else(|| "backup path has no parent directory".to_string())?;
    if target_parent != backup_parent {
        return Err("backup must reside in the same directory as the target file".to_string());
    }
    let target_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "invalid target filename".to_string())?;
    let backup_name = backup
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "invalid backup filename".to_string())?;
    let expected_prefix = format!("{target_name}{BACKUP_MARKER}");
    if !backup_name.starts_with(&expected_prefix) {
        return Err("selected file is not a Waylode backup for this target".to_string());
    }
    if !backup.is_file() {
        return Err(format!("backup file not found: {}", backup.display()));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Host config builders & comparators
// ---------------------------------------------------------------------------

fn canonical_mcp_binary() -> String {
    let info = crate::insights::mcp_info();
    if info.binary_found && !info.binary_path.trim().is_empty() {
        info.binary_path
    } else {
        "waylode-mcp".to_string()
    }
}

fn merge_mcp_servers_json(existing: Option<&str>, binary_path: &str) -> Result<String, String> {
    let mut root = match existing {
        Some(raw) if !raw.trim().is_empty() => {
            serde_json::from_str::<Value>(raw).map_err(|e| format!("invalid JSON: {e}"))?
        }
        _ => json!({}),
    };
    let obj = root
        .as_object_mut()
        .ok_or_else(|| "expected top-level JSON object".to_string())?;
    let servers = obj
        .entry("mcpServers".to_string())
        .or_insert_with(|| json!({}));
    let servers_obj = servers
        .as_object_mut()
        .ok_or_else(|| "`mcpServers` must be a JSON object".to_string())?;
    servers_obj.insert(
        "waylode".to_string(),
        json!({
            "type": "stdio",
            "command": binary_path,
        }),
    );
    serde_json::to_string_pretty(&root)
        .map(|s| format!("{s}\n"))
        .map_err(|e| format!("failed to format JSON: {e}"))
}

fn merge_opencode_json(existing: Option<&str>, binary_path: &str) -> Result<String, String> {
    let mut root = match existing {
        Some(raw) if !raw.trim().is_empty() => {
            serde_json::from_str::<Value>(raw).map_err(|e| format!("invalid JSON: {e}"))?
        }
        _ => json!({}),
    };
    let obj = root
        .as_object_mut()
        .ok_or_else(|| "expected top-level JSON object".to_string())?;
    let mcp = obj.entry("mcp".to_string()).or_insert_with(|| json!({}));
    let mcp_obj = mcp
        .as_object_mut()
        .ok_or_else(|| "`mcp` must be a JSON object".to_string())?;
    mcp_obj.insert(
        "waylode".to_string(),
        json!({
            "type": "local",
            "command": [binary_path],
        }),
    );
    serde_json::to_string_pretty(&root)
        .map(|s| format!("{s}\n"))
        .map_err(|e| format!("failed to format JSON: {e}"))
}

fn merge_codex_toml(existing: Option<&str>, binary_path: &str) -> Result<String, String> {
    let escaped = binary_path.replace('\\', "\\\\").replace('"', "\\\"");
    let section_header = "[mcp_servers.waylode]";
    let desired_block = format!("{section_header}\ncommand = \"{escaped}\"\nargs = []\n");

    let Some(raw) = existing.filter(|s| !s.trim().is_empty()) else {
        return Ok(desired_block);
    };

    // Replace existing [mcp_servers.waylode] table if present, otherwise append.
    let mut out = Vec::new();
    let mut in_target = false;
    let mut replaced = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_target {
                in_target = false;
            }
            if trimmed == section_header {
                in_target = true;
                replaced = true;
                out.push(section_header.to_string());
                out.push(format!("command = \"{escaped}\""));
                out.push("args = []".to_string());
                continue;
            }
        }
        if !in_target {
            out.push(line.to_string());
        }
    }
    if !replaced {
        if !out.is_empty() && !out.last().is_some_and(|l| l.is_empty()) {
            out.push(String::new());
        }
        out.push(section_header.to_string());
        out.push(format!("command = \"{escaped}\""));
        out.push("args = []".to_string());
    }
    let mut joined = out.join("\n");
    if !joined.ends_with('\n') {
        joined.push('\n');
    }
    Ok(joined)
}

fn is_mcp_servers_in_sync(raw: &str, binary_path: &str) -> bool {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    let Some(entry) = val.get("mcpServers").and_then(|s| s.get("waylode")) else {
        return false;
    };
    entry.get("command").and_then(Value::as_str) == Some(binary_path)
}

fn is_opencode_in_sync(raw: &str, binary_path: &str) -> bool {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    let Some(entry) = val.get("mcp").and_then(|s| s.get("waylode")) else {
        return false;
    };
    let Some(cmd) = entry.get("command").and_then(Value::as_array) else {
        return false;
    };
    cmd.first().and_then(Value::as_str) == Some(binary_path) && cmd.len() == 1
}

fn parse_toml_string_literal(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return Some(out);
    }
    if let Some(inner) = trimmed
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
    {
        return Some(inner.to_string());
    }
    None
}

fn is_codex_in_sync(raw: &str, binary_path: &str) -> bool {
    let mut in_waylode_section = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_waylode_section = trimmed == "[mcp_servers.waylode]";
            continue;
        }
        if !in_waylode_section {
            continue;
        }
        if let Some((key, val)) = trimmed.split_once('=') {
            if key.trim() == "command" {
                // Strip trailing inline comment outside quotes if any
                let val_clean = val.trim();
                if let Some(parsed) = parse_toml_string_literal(val_clean) {
                    return parsed == binary_path;
                }
            }
        }
    }
    false
}

#[derive(Clone, Copy)]
enum HostFormat {
    McpServersJson,
    OpenCodeJson,
    CodexToml,
}

struct TargetSpec {
    id: &'static str,
    host: &'static str,
    label: &'static str,
    scope: &'static str,
    path: PathBuf,
    format: HostFormat,
}

fn build_target_specs(home: Option<&Path>, repo_path: Option<&Path>) -> Vec<TargetSpec> {
    let mut specs = Vec::new();
    if let Some(repo) = repo_path.filter(|p| !p.as_os_str().is_empty()) {
        specs.push(TargetSpec {
            id: "project_mcp",
            host: "project",
            label: "Project .mcp.json",
            scope: "repository",
            path: repo.join(".mcp.json"),
            format: HostFormat::McpServersJson,
        });
    }
    if let Some(home) = home {
        specs.push(TargetSpec {
            id: "claude_code",
            host: "claude",
            label: "Claude Code (~/.claude.json)",
            scope: "global",
            path: home.join(".claude.json"),
            format: HostFormat::McpServersJson,
        });
        specs.push(TargetSpec {
            id: "cursor",
            host: "cursor",
            label: "Cursor (~/.cursor/mcp.json)",
            scope: "global",
            path: home.join(".cursor/mcp.json"),
            format: HostFormat::McpServersJson,
        });
        specs.push(TargetSpec {
            id: "codex",
            host: "codex",
            label: "Codex (~/.codex/config.toml)",
            scope: "global",
            path: home.join(".codex/config.toml"),
            format: HostFormat::CodexToml,
        });
        specs.push(TargetSpec {
            id: "opencode",
            host: "opencode",
            label: "OpenCode (~/.config/opencode/opencode.json)",
            scope: "global",
            path: home.join(".config/opencode/opencode.json"),
            format: HostFormat::OpenCodeJson,
        });
    }
    specs
}

fn read_bounded(path: &Path) -> Result<String, String> {
    let meta = fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > MAX_HOST_CONFIG_BYTES {
        return Err(format!(
            "file exceeds {MAX_HOST_CONFIG_BYTES}-byte safety limit"
        ));
    }
    fs::read_to_string(path).map_err(|e| e.to_string())
}

fn evaluate_target(spec: &TargetSpec, binary_path: &str) -> HostSyncTarget {
    let path_str = spec.path.to_string_lossy().into_owned();
    let backups = list_backups_for(&spec.path);
    let exists = spec.path.is_file();
    let label_for_diff = spec
        .path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(spec.id);

    if !exists {
        let proposed = match spec.format {
            HostFormat::McpServersJson => merge_mcp_servers_json(None, binary_path),
            HostFormat::OpenCodeJson => merge_opencode_json(None, binary_path),
            HostFormat::CodexToml => merge_codex_toml(None, binary_path),
        }
        .unwrap_or_default();
        let diff = unified_diff(label_for_diff, "", &proposed);
        return HostSyncTarget {
            id: spec.id.to_string(),
            host: spec.host.to_string(),
            label: spec.label.to_string(),
            path: path_str,
            scope: spec.scope.to_string(),
            exists: false,
            status: HostSyncStatus::Missing,
            detail: "Config file does not exist yet; syncing will create it with Waylode MCP."
                .to_string(),
            unified_diff: diff,
            current_content: String::new(),
            proposed_content: proposed,
            backups,
        };
    }

    let current = match read_bounded(&spec.path) {
        Ok(raw) => raw,
        Err(err) => {
            return HostSyncTarget {
                id: spec.id.to_string(),
                host: spec.host.to_string(),
                label: spec.label.to_string(),
                path: path_str,
                scope: spec.scope.to_string(),
                exists: true,
                status: HostSyncStatus::Unreadable,
                detail: format!("Could not read config: {err}"),
                unified_diff: String::new(),
                current_content: String::new(),
                proposed_content: String::new(),
                backups,
            };
        }
    };

    let in_sync = match spec.format {
        HostFormat::McpServersJson => is_mcp_servers_in_sync(&current, binary_path),
        HostFormat::OpenCodeJson => is_opencode_in_sync(&current, binary_path),
        HostFormat::CodexToml => is_codex_in_sync(&current, binary_path),
    };

    let merged = match spec.format {
        HostFormat::McpServersJson => merge_mcp_servers_json(Some(&current), binary_path),
        HostFormat::OpenCodeJson => merge_opencode_json(Some(&current), binary_path),
        HostFormat::CodexToml => merge_codex_toml(Some(&current), binary_path),
    };

    match merged {
        Err(err) => HostSyncTarget {
            id: spec.id.to_string(),
            host: spec.host.to_string(),
            label: spec.label.to_string(),
            path: path_str,
            scope: spec.scope.to_string(),
            exists: true,
            status: HostSyncStatus::Unreadable,
            detail: format!("Existing file could not be parsed: {err}"),
            unified_diff: String::new(),
            current_content: current,
            proposed_content: String::new(),
            backups,
        },
        Ok(_proposed) if in_sync => HostSyncTarget {
            id: spec.id.to_string(),
            host: spec.host.to_string(),
            label: spec.label.to_string(),
            path: path_str,
            scope: spec.scope.to_string(),
            exists: true,
            status: HostSyncStatus::InSync,
            detail: "Waylode MCP entry matches canonical binary path.".to_string(),
            unified_diff: String::new(),
            current_content: current.clone(),
            proposed_content: current,
            backups,
        },
        Ok(proposed) => {
            let diff = unified_diff(label_for_diff, &current, &proposed);
            HostSyncTarget {
                id: spec.id.to_string(),
                host: spec.host.to_string(),
                label: spec.label.to_string(),
                path: path_str,
                scope: spec.scope.to_string(),
                exists: true,
                status: HostSyncStatus::Drifted,
                detail: "Waylode MCP entry is missing or points to a different command."
                    .to_string(),
                unified_diff: diff,
                current_content: current,
                proposed_content: proposed,
                backups,
            }
        }
    }
}

pub fn preview_host_sync_with_roots(
    home: Option<&Path>,
    appdata: Option<&Path>,
    repo_path: Option<&Path>,
    binary_path: &str,
) -> Result<HostSyncReport, CommandError> {
    let import_preview =
        preview_workspace_imports_with_roots(home, appdata, ImportSourceFilter::All, None)?;
    let specs = build_target_specs(home, repo_path);
    let targets: Vec<HostSyncTarget> = specs
        .iter()
        .map(|spec| evaluate_target(spec, binary_path))
        .collect();
    let drifted_count = targets
        .iter()
        .filter(|t| matches!(t.status, HostSyncStatus::Drifted | HostSyncStatus::Missing))
        .count();
    let in_sync_count = targets
        .iter()
        .filter(|t| t.status == HostSyncStatus::InSync)
        .count();

    Ok(HostSyncReport {
        canonical_binary: binary_path.to_string(),
        canonical_server_name: "waylode".to_string(),
        targets,
        discovered_mcps: import_preview.mcp_servers,
        warnings: import_preview.warnings,
        drifted_count,
        in_sync_count,
    })
}

pub fn apply_host_sync_with_roots(
    home: Option<&Path>,
    appdata: Option<&Path>,
    repo_path: Option<&Path>,
    binary_path: &str,
    target_ids: &[String],
) -> Result<HostSyncApplyResult, CommandError> {
    let specs = build_target_specs(home, repo_path);
    let mut receipts = Vec::new();

    for target_id in target_ids {
        let Some(spec) = specs.iter().find(|s| s.id == target_id) else {
            receipts.push(HostSyncApplyReceipt {
                id: target_id.clone(),
                path: String::new(),
                applied: false,
                backup_path: None,
                message: format!("Unknown host sync target '{target_id}'."),
            });
            continue;
        };
        let evaluated = evaluate_target(spec, binary_path);
        match evaluated.status {
            HostSyncStatus::InSync => {
                receipts.push(HostSyncApplyReceipt {
                    id: evaluated.id,
                    path: evaluated.path,
                    applied: false,
                    backup_path: None,
                    message: "Already in sync; no write needed.".to_string(),
                });
            }
            HostSyncStatus::Unreadable => {
                receipts.push(HostSyncApplyReceipt {
                    id: evaluated.id,
                    path: evaluated.path,
                    applied: false,
                    backup_path: None,
                    message: evaluated.detail,
                });
            }
            HostSyncStatus::Drifted | HostSyncStatus::Missing => {
                let backup = create_timestamped_backup(&spec.path).map_err(CommandError::plain)?;
                atomic_write(&spec.path, &evaluated.proposed_content)
                    .map_err(CommandError::plain)?;
                receipts.push(HostSyncApplyReceipt {
                    id: evaluated.id,
                    path: evaluated.path,
                    applied: true,
                    backup_path: backup.map(|p| p.to_string_lossy().into_owned()),
                    message: "Updated atomically with canonical Waylode MCP entry.".to_string(),
                });
            }
        }
    }

    let report = preview_host_sync_with_roots(home, appdata, repo_path, binary_path)?;
    Ok(HostSyncApplyResult { receipts, report })
}

pub fn rollback_file(target_path: &Path, backup_path: &Path) -> Result<String, CommandError> {
    verify_backup_for(target_path, backup_path).map_err(CommandError::plain)?;
    let content = fs::read_to_string(backup_path)
        .map_err(|e| CommandError::plain(format!("failed to read backup: {e}")))?;
    atomic_write(target_path, &content).map_err(CommandError::plain)?;
    Ok(format!(
        "Restored {} from backup {}",
        target_path.display(),
        backup_path.display()
    ))
}

// ---------------------------------------------------------------------------
// Project rule files (CLAUDE.md, AGENTS.md, .cursor/rules/*.mdc)
// ---------------------------------------------------------------------------

fn validate_rule_rel_path(rel_path: &str) -> Result<PathBuf, CommandError> {
    let trimmed = rel_path.trim().replace('\\', "/");
    if trimmed == "CLAUDE.md" || trimmed == "AGENTS.md" {
        return Ok(PathBuf::from(trimmed));
    }
    if let Some(rest) = trimmed.strip_prefix(".cursor/rules/") {
        if rest.ends_with(".mdc") && !rest.contains('/') && !rest.contains("..") && rest.len() > 4 {
            let p = PathBuf::from(&trimmed);
            if p.components().all(|c| matches!(c, Component::Normal(_))) {
                return Ok(p);
            }
        }
    }
    Err(CommandError::plain(format!(
        "Unsupported rule file path '{rel_path}'. Allowed: CLAUDE.md, AGENTS.md, or .cursor/rules/*.mdc."
    )))
}

fn is_devmap_managed_content(content: &str) -> bool {
    content.contains("<!-- devmap:owned -->")
        || content.contains("<!-- agent-navigation:start -->")
        || content.contains("generated locally by `devmap integrate")
}

fn is_protected_user_authored(exists: bool, content: &str) -> bool {
    exists && !content.trim().is_empty() && !content.contains("<!-- devmap:owned -->")
}

pub fn list_rule_files(repo_path: &Path) -> Result<Vec<RuleFileEntry>, CommandError> {
    if !repo_path.is_dir() {
        return Err(CommandError::plain(format!(
            "Repository directory does not exist: {}",
            repo_path.display()
        )));
    }
    let mut rels: Vec<(String, String, String)> = vec![
        (
            "CLAUDE.md".to_string(),
            "CLAUDE.md".to_string(),
            "Claude Code".to_string(),
        ),
        (
            "AGENTS.md".to_string(),
            "AGENTS.md".to_string(),
            "Codex / Shared".to_string(),
        ),
    ];

    let cursor_rules_dir = repo_path.join(".cursor/rules");
    let mut found_mdc = false;
    if let Ok(entries) = fs::read_dir(&cursor_rules_dir) {
        let mut mdc_names: Vec<String> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let s = name.to_str()?;
                if s.ends_with(".mdc") && !s.contains(BACKUP_MARKER) && entry.path().is_file() {
                    Some(s.to_string())
                } else {
                    None
                }
            })
            .collect();
        mdc_names.sort();
        for name in mdc_names {
            found_mdc = true;
            rels.push((format!(".cursor/rules/{name}"), name, "Cursor".to_string()));
        }
    }
    if !found_mdc {
        rels.push((
            ".cursor/rules/devmap.mdc".to_string(),
            "devmap.mdc".to_string(),
            "Cursor".to_string(),
        ));
    }

    let mut out = Vec::with_capacity(rels.len());
    for (rel_path, label, host_hint) in rels {
        let full = repo_path.join(&rel_path);
        let exists = full.is_file();
        let (content, size_bytes) = if exists {
            let meta = fs::metadata(&full).ok();
            let bytes = meta.map(|m| m.len()).unwrap_or(0);
            let text = fs::read_to_string(&full).unwrap_or_default();
            (text, bytes)
        } else {
            (String::new(), 0)
        };
        out.push(RuleFileEntry {
            rel_path,
            label,
            host_hint,
            exists,
            protected: is_protected_user_authored(exists, &content),
            devmap_managed: is_devmap_managed_content(&content),
            size_bytes,
            backups: list_backups_for(&full),
        });
    }
    Ok(out)
}

pub fn read_rule_file(repo_path: &Path, rel_path: &str) -> Result<RuleFileContent, CommandError> {
    let valid_rel = validate_rule_rel_path(rel_path)?;
    let full = repo_path.join(&valid_rel);
    let exists = full.is_file();
    let content = if exists {
        let meta = fs::metadata(&full)
            .map_err(|e| CommandError::plain(format!("failed to stat rule file: {e}")))?;
        if meta.len() as usize > MAX_RULE_FILE_BYTES {
            return Err(CommandError::plain(format!(
                "Rule file exceeds {MAX_RULE_FILE_BYTES}-byte editor limit."
            )));
        }
        fs::read_to_string(&full)
            .map_err(|e| CommandError::plain(format!("failed to read rule file: {e}")))?
    } else {
        String::new()
    };
    Ok(RuleFileContent {
        rel_path: valid_rel.to_string_lossy().replace('\\', "/"),
        exists,
        protected: is_protected_user_authored(exists, &content),
        devmap_managed: is_devmap_managed_content(&content),
        content,
        backups: list_backups_for(&full),
    })
}

pub fn save_rule_file(
    repo_path: &Path,
    rel_path: &str,
    content: &str,
) -> Result<RuleFileSaveResult, CommandError> {
    if content.len() > MAX_RULE_FILE_BYTES {
        return Err(CommandError::plain(format!(
            "Rule file content exceeds {MAX_RULE_FILE_BYTES}-byte limit."
        )));
    }
    let valid_rel = validate_rule_rel_path(rel_path)?;
    let full = repo_path.join(&valid_rel);
    let before = if full.is_file() {
        fs::read_to_string(&full).unwrap_or_default()
    } else {
        String::new()
    };
    let normalized_rel = valid_rel.to_string_lossy().replace('\\', "/");
    let diff = unified_diff(&normalized_rel, &before, content);
    let backup = create_timestamped_backup(&full).map_err(CommandError::plain)?;
    atomic_write(&full, content).map_err(CommandError::plain)?;
    Ok(RuleFileSaveResult {
        rel_path: normalized_rel,
        backup_path: backup.map(|p| p.to_string_lossy().into_owned()),
        unified_diff: diff,
        backups: list_backups_for(&full),
    })
}

pub fn rollback_rule_file(
    repo_path: &Path,
    rel_path: &str,
    backup_path: &Path,
) -> Result<RuleFileContent, CommandError> {
    let valid_rel = validate_rule_rel_path(rel_path)?;
    let full = repo_path.join(&valid_rel);
    rollback_file(&full, backup_path)?;
    read_rule_file(repo_path, rel_path)
}

// ---------------------------------------------------------------------------
// Tauri IPC commands
// ---------------------------------------------------------------------------

fn resolve_home_and_appdata() -> (Option<PathBuf>, Option<PathBuf>) {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    (home, appdata)
}

#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_host_sync_preview(repo_path: Option<String>) -> Result<HostSyncReport, IpcError> {
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_host_sync_preview"), move || {
            let (home, appdata) = resolve_home_and_appdata();
            let binary = canonical_mcp_binary();
            preview_host_sync_with_roots(
                home.as_deref(),
                appdata.as_deref(),
                repo_path.as_deref().map(Path::new),
                &binary,
            )
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("host sync preview task failed: {e}")))?
}

#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_host_sync_apply(
    repo_path: Option<String>,
    targets: Vec<String>,
) -> Result<HostSyncApplyResult, IpcError> {
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_host_sync_apply"), move || {
            let (home, appdata) = resolve_home_and_appdata();
            let binary = canonical_mcp_binary();
            apply_host_sync_with_roots(
                home.as_deref(),
                appdata.as_deref(),
                repo_path.as_deref().map(Path::new),
                &binary,
                &targets,
            )
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("host sync apply task failed: {e}")))?
}

#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_host_sync_rollback(
    target_path: String,
    backup_path: String,
) -> Result<String, IpcError> {
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_host_sync_rollback"), move || {
            rollback_file(Path::new(&target_path), Path::new(&backup_path))
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("host sync rollback task failed: {e}")))?
}

#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_rule_files_list(repo_path: String) -> Result<Vec<RuleFileEntry>, IpcError> {
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_rule_files_list"), move || {
            list_rule_files(Path::new(&repo_path))
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("rule files list task failed: {e}")))?
}

#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_rule_file_read(
    repo_path: String,
    rel_path: String,
) -> Result<RuleFileContent, IpcError> {
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_rule_file_read"), move || {
            read_rule_file(Path::new(&repo_path), &rel_path)
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("rule file read task failed: {e}")))?
}

#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_rule_file_save(
    repo_path: String,
    rel_path: String,
    content: String,
) -> Result<RuleFileSaveResult, IpcError> {
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_rule_file_save"), move || {
            save_rule_file(Path::new(&repo_path), &rel_path, &content)
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("rule file save task failed: {e}")))?
}

#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_rule_file_rollback(
    repo_path: String,
    rel_path: String,
    backup_path: String,
) -> Result<RuleFileContent, IpcError> {
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_rule_file_rollback"), move || {
            rollback_rule_file(Path::new(&repo_path), &rel_path, Path::new(&backup_path))
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("rule file rollback task failed: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_sync_detects_drift_preserves_other_servers_and_supports_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo = dir.path().join("repo");
        fs::create_dir_all(home.join(".cursor")).unwrap();
        fs::create_dir_all(home.join(".codex")).unwrap();
        fs::create_dir_all(home.join(".config/opencode")).unwrap();
        fs::create_dir_all(&repo).unwrap();

        // Seed existing Cursor config with a third-party MCP server + stale waylode path.
        let cursor_path = home.join(".cursor/mcp.json");
        let initial_cursor = r#"{
  "mcpServers": {
    "github": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"] },
    "waylode": { "type": "stdio", "command": "/old/waylode-mcp" }
  }
}
"#;
        fs::write(&cursor_path, initial_cursor).unwrap();

        let binary = "/usr/local/bin/waylode-mcp";
        let preview = preview_host_sync_with_roots(Some(&home), None, Some(&repo), binary).unwrap();
        assert_eq!(preview.targets.len(), 5);

        let cursor_target = preview
            .targets
            .iter()
            .find(|t| t.id == "cursor")
            .expect("cursor target");
        assert_eq!(cursor_target.status, HostSyncStatus::Drifted);
        assert!(cursor_target
            .unified_diff
            .contains("-    \"command\": \"/old/waylode-mcp\""));
        assert!(cursor_target
            .unified_diff
            .contains("+    \"command\": \"/usr/local/bin/waylode-mcp\""));

        // Apply to all 5 targets atomically.
        let all_ids: Vec<String> = preview.targets.iter().map(|t| t.id.clone()).collect();
        let applied =
            apply_host_sync_with_roots(Some(&home), None, Some(&repo), binary, &all_ids).unwrap();
        assert_eq!(applied.report.drifted_count, 0);
        assert_eq!(applied.report.in_sync_count, 5);

        // Verify Cursor preserved third-party `github` server and created a backup.
        let cursor_after: Value =
            serde_json::from_str(&fs::read_to_string(&cursor_path).unwrap()).unwrap();
        assert_eq!(cursor_after["mcpServers"]["github"]["command"], "npx");
        assert_eq!(cursor_after["mcpServers"]["waylode"]["command"], binary);

        let cursor_receipt = applied
            .receipts
            .iter()
            .find(|r| r.id == "cursor")
            .expect("cursor receipt");
        let backup = cursor_receipt
            .backup_path
            .as_ref()
            .expect("backup created for existing file");
        assert!(Path::new(backup).is_file());

        // Verify OpenCode format.
        let opencode_after: Value = serde_json::from_str(
            &fs::read_to_string(home.join(".config/opencode/opencode.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(opencode_after["mcp"]["waylode"]["type"], "local");
        assert_eq!(opencode_after["mcp"]["waylode"]["command"][0], binary);

        // Rollback Cursor and verify original content is restored.
        rollback_file(&cursor_path, Path::new(backup)).unwrap();
        assert_eq!(fs::read_to_string(&cursor_path).unwrap(), initial_cursor);
    }

    #[test]
    fn rule_files_enforces_confinement_protects_user_files_and_rolls_back() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();

        assert!(read_rule_file(repo, "../secret.md").is_err());
        assert!(read_rule_file(repo, ".cursor/rules/../../evil.mdc").is_err());
        assert!(read_rule_file(repo, "README.md").is_err());

        fs::write(
            repo.join("CLAUDE.md"),
            "# Team Rules\nKeep commits small.\n",
        )
        .unwrap();
        let listed = list_rule_files(repo).unwrap();
        let claude = listed.iter().find(|r| r.rel_path == "CLAUDE.md").unwrap();
        assert!(claude.exists);
        assert!(claude.protected);
        assert!(!claude.devmap_managed);

        let saved = save_rule_file(repo, "CLAUDE.md", "# Team Rules\nUpdated.\n").unwrap();
        assert!(saved.unified_diff.contains("-Keep commits small."));
        assert!(saved.unified_diff.contains("+Updated."));
        let backup = saved.backup_path.expect("backup for existing CLAUDE.md");

        let restored = rollback_rule_file(repo, "CLAUDE.md", Path::new(&backup)).unwrap();
        assert_eq!(restored.content, "# Team Rules\nKeep commits small.\n");
    }
}
