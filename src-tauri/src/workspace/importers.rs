//! Read-only, non-destructive importers for migrating repositories, workspace
//! groups, and MCP server entries from VS Code / Cursor (`.code-workspace`
//! JSONC + `~/.cursor/mcp.json`), GitKraken recent profiles, Claude Code
//! (`~/.claude.json`), Codex (`~/.codex/config.toml`), and Conductor
//! (`~/.conductor/settings.toml`, `.conductor/settings.toml`,
//! `.conductor/settings.local.toml`, `conductor.json`).
//!
//! Never mutates any external configuration file.

use crate::ipc_error::{CommandError, IpcError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_IMPORT_FILE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceImportPreview {
    pub scanned_sources: Vec<String>,
    pub repositories: Vec<ImportedRepoEntry>,
    pub mcp_servers: Vec<ImportedMcpEntry>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedRepoEntry {
    pub path: String,
    pub name: String,
    pub source: String,
    pub group: Option<String>,
    pub exists: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedMcpEntry {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub source: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceImportApplyReceipt {
    pub saved_count: usize,
    pub total_count: usize,
    pub servers: Vec<crate::tool_config::ImportedMcpServer>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportSourceFilter {
    All,
    Vscode,
    Cursor,
    GitKraken,
    ClaudeCode,
    Codex,
    Conductor,
    CodeWorkspace,
}

impl ImportSourceFilter {
    pub fn parse(raw: Option<&str>) -> Result<Self, CommandError> {
        let Some(kind) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(Self::All);
        };
        match kind.to_ascii_lowercase().as_str() {
            "all" => Ok(Self::All),
            "vscode" | "vs_code" | "code" => Ok(Self::Vscode),
            "cursor" => Ok(Self::Cursor),
            "gitkraken" | "git_kraken" => Ok(Self::GitKraken),
            "claude" | "claude_code" | "claudecode" => Ok(Self::ClaudeCode),
            "codex" => Ok(Self::Codex),
            "conductor" => Ok(Self::Conductor),
            "code_workspace" | "workspace" => Ok(Self::CodeWorkspace),
            other => Err(CommandError::plain(format!(
                "Unsupported workspace import source '{other}'"
            ))),
        }
    }

    fn includes(self, target: Self) -> bool {
        self == Self::All || self == target
    }
}

/// Wave-3 IPC entry point (registered in `lib.rs` at Wave-3 integration).
#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_workspace_import_preview(
    source_kind: Option<String>,
    custom_path: Option<String>,
) -> Result<WorkspaceImportPreview, IpcError> {
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_workspace_import_preview"), move || {
            preview_workspace_imports(source_kind.as_deref(), custom_path.as_deref())
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("workspace import preview task failed: {e}")))?
}

/// Validates and persists user-selected MCP servers into Waylode's `tools.json`
/// without mutating any external editor configuration file.
#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_workspace_import_apply(
    mcp_servers: Vec<ImportedMcpEntry>,
) -> Result<WorkspaceImportApplyReceipt, IpcError> {
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_workspace_import_apply"), move || {
            apply_workspace_import(mcp_servers)
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("workspace import apply task failed: {e}")))?
}

/// Converts discovered MCP entries into validated `ImportedMcpServer` records
/// and merges them into Waylode's `tools.json`.
pub fn apply_workspace_import(
    mcp_servers: Vec<ImportedMcpEntry>,
) -> Result<WorkspaceImportApplyReceipt, CommandError> {
    let saved_count = mcp_servers.len();
    let incoming: Vec<crate::tool_config::ImportedMcpServer> = mcp_servers
        .into_iter()
        .map(|entry| {
            let source = entry.source.trim();
            let name = entry.name.trim();
            let id = if source.is_empty() {
                name.to_owned()
            } else {
                format!("{source}:{name}")
            };
            crate::tool_config::ImportedMcpServer {
                id,
                name: entry.name,
                command: entry.command,
                args: entry.args,
                source: entry.source,
            }
        })
        .collect();
    let servers =
        crate::tool_config::merge_imported_mcp_servers(incoming).map_err(CommandError::plain)?;
    Ok(WorkspaceImportApplyReceipt {
        saved_count,
        total_count: servers.len(),
        servers,
    })
}

/// Scans configured external workspace/MCP files read-only and returns a
/// previewable list of repositories, workspace groups, and MCP servers.
pub fn preview_workspace_imports(
    source_kind: Option<&str>,
    custom_path: Option<&str>,
) -> Result<WorkspaceImportPreview, CommandError> {
    let filter = ImportSourceFilter::parse(source_kind)?;
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    preview_workspace_imports_with_roots(
        home.as_deref(),
        appdata.as_deref(),
        filter,
        custom_path.map(Path::new),
    )
}

pub fn preview_workspace_imports_with_roots(
    home: Option<&Path>,
    appdata: Option<&Path>,
    filter: ImportSourceFilter,
    custom_path: Option<&Path>,
) -> Result<WorkspaceImportPreview, CommandError> {
    let mut acc = Accumulator::default();

    if let Some(custom) = custom_path.filter(|p| !p.as_os_str().is_empty()) {
        scan_custom_path(custom, &mut acc);
        return Ok(acc.finish());
    }

    let Some(home) = home else {
        acc.warnings
            .push("Home directory is unavailable; skipping user profile scan".to_owned());
        return Ok(acc.finish());
    };

    if filter.includes(ImportSourceFilter::Vscode)
        || filter.includes(ImportSourceFilter::CodeWorkspace)
    {
        for user_dir in editor_user_dirs(home, appdata, "Code") {
            scan_editor_storage(&user_dir, "vscode", &mut acc);
        }
    }

    if filter.includes(ImportSourceFilter::Cursor)
        || filter.includes(ImportSourceFilter::CodeWorkspace)
    {
        for user_dir in editor_user_dirs(home, appdata, "Cursor") {
            scan_editor_storage(&user_dir, "cursor", &mut acc);
        }
        let cursor_mcp = home.join(".cursor/mcp.json");
        if cursor_mcp.is_file() {
            scan_mcp_json_file(&cursor_mcp, "cursor", &mut acc);
        }
    }

    if filter.includes(ImportSourceFilter::GitKraken) {
        scan_gitkraken(home, appdata, &mut acc);
    }

    if filter.includes(ImportSourceFilter::ClaudeCode) {
        let claude_json = home.join(".claude.json");
        if claude_json.is_file() {
            scan_claude_json(&claude_json, &mut acc);
        }
        let claude_mcp = home.join(".claude/mcp.json");
        if claude_mcp.is_file() {
            scan_mcp_json_file(&claude_mcp, "claude_code", &mut acc);
        }
    }

    if filter.includes(ImportSourceFilter::Codex) {
        let codex_toml = home.join(".codex/config.toml");
        if codex_toml.is_file() {
            scan_codex_toml(&codex_toml, &mut acc);
        }
    }

    if filter.includes(ImportSourceFilter::Conductor) {
        let conductor_toml = home.join(".conductor/settings.toml");
        if conductor_toml.is_file() {
            scan_conductor_toml(&conductor_toml, &mut acc);
        }
        let conductor_local_toml = home.join(".conductor/settings.local.toml");
        if conductor_local_toml.is_file() {
            scan_conductor_toml(&conductor_local_toml, &mut acc);
        }
    }

    Ok(acc.finish())
}

#[derive(Default)]
struct Accumulator {
    scanned_sources: BTreeSet<String>,
    seen_repos: BTreeSet<(String, String)>,
    repositories: Vec<ImportedRepoEntry>,
    seen_mcps: BTreeSet<(String, String, String)>,
    mcp_servers: Vec<ImportedMcpEntry>,
    warnings: Vec<String>,
}

impl Accumulator {
    fn record_source(&mut self, path: &Path) {
        self.scanned_sources.insert(path.display().to_string());
    }

    fn push_repo(&mut self, raw_path: &str, name: Option<&str>, source: &str, group: Option<&str>) {
        let Some(resolved) = normalize_repo_path(raw_path, None) else {
            return;
        };
        self.push_resolved_repo(&resolved, name, source, group);
    }

    fn push_resolved_repo(
        &mut self,
        path: &Path,
        name: Option<&str>,
        source: &str,
        group: Option<&str>,
    ) {
        let path_str = path.to_string_lossy().into_owned();
        if path_str.trim().is_empty() {
            return;
        }
        if !self
            .seen_repos
            .insert((source.to_owned(), path_str.clone()))
        {
            return;
        }
        let derived_name = name
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .or_else(|| path.file_name().and_then(|n| n.to_str()).map(str::to_owned))
            .unwrap_or_else(|| path_str.clone());
        self.repositories.push(ImportedRepoEntry {
            exists: path.is_dir(),
            path: path_str,
            name: derived_name,
            source: source.to_owned(),
            group: group
                .map(str::trim)
                .filter(|g| !g.is_empty())
                .map(str::to_owned),
        });
    }

    fn push_mcp(&mut self, name: &str, command: &str, args: Vec<String>, source: &str) {
        let name = name.trim();
        let command = dc_redact::redact_secrets(command.trim());
        if name.is_empty() || command.is_empty() {
            return;
        }
        let clean_args: Vec<String> = args
            .into_iter()
            .map(|a| dc_redact::redact_secrets(&a))
            .collect();
        if !self
            .seen_mcps
            .insert((source.to_owned(), name.to_owned(), command.clone()))
        {
            return;
        }
        self.mcp_servers.push(ImportedMcpEntry {
            name: name.to_owned(),
            command,
            args: clean_args,
            source: source.to_owned(),
        });
    }

    fn finish(self) -> WorkspaceImportPreview {
        let mut repositories = self.repositories;
        repositories.sort_by(|a, b| {
            a.source
                .cmp(&b.source)
                .then_with(|| a.group.cmp(&b.group))
                .then_with(|| a.path.cmp(&b.path))
        });
        let mut mcp_servers = self.mcp_servers;
        mcp_servers.sort_by(|a, b| a.source.cmp(&b.source).then_with(|| a.name.cmp(&b.name)));
        WorkspaceImportPreview {
            scanned_sources: self.scanned_sources.into_iter().collect(),
            repositories,
            mcp_servers,
            warnings: self.warnings,
        }
    }
}

fn read_bounded(path: &Path) -> Result<String, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    if let Ok(meta) = file.metadata() {
        if meta.len() > MAX_IMPORT_FILE_BYTES {
            return Err(format!(
                "{} exceeds {} bytes import cap",
                path.display(),
                MAX_IMPORT_FILE_BYTES
            ));
        }
    }
    let mut text = String::new();
    file.take(MAX_IMPORT_FILE_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    if text.len() as u64 > MAX_IMPORT_FILE_BYTES {
        return Err(format!(
            "{} exceeds {} bytes import cap",
            path.display(),
            MAX_IMPORT_FILE_BYTES
        ));
    }
    Ok(text)
}

fn scan_custom_path(path: &Path, acc: &mut Accumulator) {
    if !path.exists() {
        acc.warnings.push(format!(
            "Custom import path does not exist: {}",
            path.display()
        ));
        return;
    }
    if path.is_dir() {
        let cursor_mcp = path.join(".cursor/mcp.json");
        if cursor_mcp.is_file() {
            scan_mcp_json_file(&cursor_mcp, "cursor", acc);
        }
        let dot_mcp = path.join(".mcp.json");
        if dot_mcp.is_file() {
            scan_mcp_json_file(&dot_mcp, "claude_code", acc);
        }
        for rel in [
            ".conductor/settings.toml",
            ".conductor/settings.local.toml",
            "settings.toml",
            "settings.local.toml",
        ] {
            let candidate = path.join(rel);
            if candidate.is_file()
                && (rel.starts_with(".conductor/")
                    || path.file_name().and_then(|n| n.to_str()) == Some(".conductor"))
            {
                scan_conductor_toml(&candidate, acc);
            }
        }
        let conductor_json = path.join("conductor.json");
        if conductor_json.is_file() {
            scan_conductor_json(&conductor_json, acc);
        }
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten().take(128) {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("code-workspace") && p.is_file() {
                    scan_code_workspace_file(&p, "code_workspace", acc);
                }
            }
        }
        return;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    if name.ends_with(".code-workspace") {
        scan_code_workspace_file(path, "code_workspace", acc);
    } else if name == "config.toml" {
        scan_codex_toml(path, acc);
    } else if name == "settings.toml" || name == "settings.local.toml" {
        scan_conductor_toml(path, acc);
    } else if name == "conductor.json" {
        scan_conductor_json(path, acc);
    } else if name == ".claude.json" {
        scan_claude_json(path, acc);
    } else if name.ends_with(".json") {
        // Could be mcp.json, storage.json, or GitKraken config.
        let source = if path.to_string_lossy().contains("cursor") {
            "cursor"
        } else {
            "claude_code"
        };
        scan_mcp_json_file(path, source, acc);
    } else {
        scan_gitkraken_config(path, None, acc);
    }
}

fn editor_user_dirs(home: &Path, appdata: Option<&Path>, app_name: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    dirs.push(
        home.join("Library/Application Support")
            .join(app_name)
            .join("User"),
    );
    dirs.push(home.join(".config").join(app_name).join("User"));
    if let Some(ad) = appdata {
        dirs.push(ad.join(app_name).join("User"));
    }
    dirs
}

fn scan_editor_storage(user_dir: &Path, source: &str, acc: &mut Accumulator) {
    let storage_json = user_dir.join("globalStorage/storage.json");
    if storage_json.is_file() {
        acc.record_source(&storage_json);
        match read_bounded(&storage_json).and_then(|t| {
            serde_json::from_str::<Value>(&strip_jsonc(&t)).map_err(|e| e.to_string())
        }) {
            Ok(val) => extract_editor_storage_entries(&val, source, acc),
            Err(err) => acc
                .warnings
                .push(format!("Could not parse {}: {err}", storage_json.display())),
        }
    }

    let ws_storage = user_dir.join("workspaceStorage");
    if ws_storage.is_dir() {
        if let Ok(entries) = std::fs::read_dir(&ws_storage) {
            for entry in entries.flatten().take(256) {
                let ws_json = entry.path().join("workspace.json");
                if !ws_json.is_file() {
                    continue;
                }
                acc.record_source(&ws_json);
                if let Ok(text) = read_bounded(&ws_json) {
                    if let Ok(val) = serde_json::from_str::<Value>(&strip_jsonc(&text)) {
                        if let Some(folder) = val.get("folder").and_then(Value::as_str) {
                            acc.push_repo(folder, None, source, None);
                        }
                        if let Some(ws) = val.get("workspace").and_then(Value::as_str) {
                            if let Some(ws_path) = normalize_repo_path(ws, None) {
                                if ws_path.is_file() {
                                    scan_code_workspace_file(&ws_path, source, acc);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn extract_editor_storage_entries(val: &Value, source: &str, acc: &mut Accumulator) {
    if let Some(entries) = val
        .pointer("/openedPathsList/entries")
        .and_then(Value::as_array)
    {
        for item in entries {
            if let Some(uri) = item.get("folderUri").and_then(Value::as_str) {
                acc.push_repo(uri, None, source, None);
            }
            if let Some(ws_uri) = item
                .pointer("/workspace/configPath")
                .and_then(Value::as_str)
            {
                if let Some(ws_path) = normalize_repo_path(ws_uri, None) {
                    if ws_path.is_file() {
                        scan_code_workspace_file(&ws_path, source, acc);
                    }
                }
            }
        }
    }
    if let Some(ws3) = val
        .pointer("/openedPathsList/workspaces3")
        .and_then(Value::as_array)
    {
        for item in ws3 {
            if let Some(s) = item.as_str() {
                if s.ends_with(".code-workspace") {
                    if let Some(ws_path) = normalize_repo_path(s, None) {
                        if ws_path.is_file() {
                            scan_code_workspace_file(&ws_path, source, acc);
                        }
                    }
                } else {
                    acc.push_repo(s, None, source, None);
                }
            }
        }
    }
    if let Some(obj) = val
        .pointer("/profileAssociations/workspaces")
        .and_then(Value::as_object)
    {
        for key in obj.keys() {
            if !key.ends_with(".code-workspace") {
                acc.push_repo(key, None, source, None);
            }
        }
    }
}

/// Parses a VS Code / Cursor `.code-workspace` JSONC file read-only.
fn scan_code_workspace_file(path: &Path, source: &str, acc: &mut Accumulator) {
    acc.record_source(path);
    let text = match read_bounded(path) {
        Ok(t) => t,
        Err(e) => {
            acc.warnings.push(e);
            return;
        }
    };
    match parse_code_workspace_jsonc(&text, path, source) {
        Ok(repos) => {
            for repo in repos {
                acc.push_resolved_repo(
                    Path::new(&repo.path),
                    Some(&repo.name),
                    &repo.source,
                    repo.group.as_deref(),
                );
            }
        }
        Err(err) => acc
            .warnings
            .push(format!("Could not parse {}: {err}", path.display())),
    }
}

pub fn parse_code_workspace_jsonc(
    text: &str,
    workspace_file: &Path,
    source: &str,
) -> Result<Vec<ImportedRepoEntry>, String> {
    let cleaned = strip_jsonc(text);
    let val: Value = serde_json::from_str(&cleaned).map_err(|e| format!("invalid JSONC: {e}"))?;
    let group = workspace_file
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let base_dir = workspace_file.parent();
    let folders = val
        .get("folders")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing `folders` array".to_owned())?;

    let mut out = Vec::new();
    for folder in folders {
        let raw = folder
            .get("path")
            .and_then(Value::as_str)
            .or_else(|| folder.get("uri").and_then(Value::as_str));
        let Some(raw) = raw else {
            continue;
        };
        let Some(resolved) = normalize_repo_path(raw, base_dir) else {
            continue;
        };
        let name = folder
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                resolved
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| resolved.display().to_string());
        out.push(ImportedRepoEntry {
            exists: resolved.is_dir(),
            path: resolved.to_string_lossy().into_owned(),
            name,
            source: source.to_owned(),
            group: group.clone(),
        });
    }
    Ok(out)
}

fn scan_mcp_json_file(path: &Path, source: &str, acc: &mut Accumulator) {
    acc.record_source(path);
    let text = match read_bounded(path) {
        Ok(t) => t,
        Err(e) => {
            acc.warnings.push(e);
            return;
        }
    };
    let val: Value = match serde_json::from_str(&strip_jsonc(&text)) {
        Ok(v) => v,
        Err(e) => {
            acc.warnings
                .push(format!("Could not parse {}: {e}", path.display()));
            return;
        }
    };
    extract_mcp_servers_map(&val, source, acc);
}

fn extract_mcp_servers_map(val: &Value, source: &str, acc: &mut Accumulator) {
    let Some(servers) = val.get("mcpServers").and_then(Value::as_object) else {
        return;
    };
    for (name, spec) in servers {
        if spec.get("disabled").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let command = spec
            .get("command")
            .and_then(Value::as_str)
            .or_else(|| spec.get("url").and_then(Value::as_str))
            .unwrap_or_default();
        let args = spec
            .get("args")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        acc.push_mcp(name, command, args, source);
    }
}

fn scan_claude_json(path: &Path, acc: &mut Accumulator) {
    acc.record_source(path);
    let text = match read_bounded(path) {
        Ok(t) => t,
        Err(e) => {
            acc.warnings.push(e);
            return;
        }
    };
    let val: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            acc.warnings
                .push(format!("Could not parse {}: {e}", path.display()));
            return;
        }
    };
    extract_mcp_servers_map(&val, "claude_code", acc);
    if let Some(projects) = val.get("projects").and_then(Value::as_object) {
        for (proj_path, proj_val) in projects {
            acc.push_repo(proj_path, None, "claude_code", None);
            extract_mcp_servers_map(proj_val, "claude_code", acc);
        }
    }
}

fn scan_gitkraken(home: &Path, appdata: Option<&Path>, acc: &mut Accumulator) {
    let mut roots = vec![home.join(".gitkraken")];
    if let Some(ad) = appdata {
        roots.push(ad.join(".gitkraken"));
    }
    for root in roots {
        let root_cfg = root.join("config");
        if root_cfg.is_file() {
            scan_gitkraken_config(&root_cfg, Some("default"), acc);
        }
        let profiles_dir = root.join("profiles");
        if profiles_dir.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&profiles_dir) {
                for entry in entries.flatten().take(64) {
                    let p = entry.path();
                    if !p.is_dir() {
                        continue;
                    }
                    let cfg = p.join("config");
                    if cfg.is_file() {
                        let profile_group =
                            p.file_name().and_then(|n| n.to_str()).map(str::to_owned);
                        scan_gitkraken_config(&cfg, profile_group.as_deref(), acc);
                    }
                }
            }
        }
    }
}

fn scan_gitkraken_config(path: &Path, default_group: Option<&str>, acc: &mut Accumulator) {
    acc.record_source(path);
    let text = match read_bounded(path) {
        Ok(t) => t,
        Err(e) => {
            acc.warnings.push(e);
            return;
        }
    };
    let val: Value = match serde_json::from_str(&strip_jsonc(&text)) {
        Ok(v) => v,
        Err(e) => {
            acc.warnings
                .push(format!("Could not parse {}: {e}", path.display()));
            return;
        }
    };
    let profile_name = val
        .get("profileName")
        .or_else(|| val.get("name"))
        .and_then(Value::as_str)
        .or(default_group);

    for key in ["recentRepos", "repositories", "projects", "recentProjects"] {
        if let Some(arr) = val.get(key).and_then(Value::as_array) {
            for item in arr {
                match item {
                    Value::String(s) => acc.push_repo(s, None, "gitkraken", profile_name),
                    Value::Object(obj) => {
                        let raw = obj
                            .get("path")
                            .or_else(|| obj.get("repoPath"))
                            .or_else(|| obj.get("root"))
                            .and_then(Value::as_str);
                        let name = obj.get("name").and_then(Value::as_str);
                        if let Some(raw) = raw {
                            acc.push_repo(raw, name, "gitkraken", profile_name);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn scan_codex_toml(path: &Path, acc: &mut Accumulator) {
    acc.record_source(path);
    let text = match read_bounded(path) {
        Ok(t) => t,
        Err(e) => {
            acc.warnings.push(e);
            return;
        }
    };
    let (repos, mcps) = parse_codex_toml(&text);
    for r in repos {
        acc.push_repo(&r, None, "codex", None);
    }
    for m in mcps {
        acc.push_mcp(&m.name, &m.command, m.args, "codex");
    }
}

/// Parses `[mcp_servers.<name>]` and `[projects."<path>"]` tables from a Codex
/// `config.toml` without pulling a new TOML crate.
pub fn parse_codex_toml(text: &str) -> (Vec<String>, Vec<ImportedMcpEntry>) {
    #[derive(Default)]
    struct PendingMcp {
        command: Option<String>,
        url: Option<String>,
        args: Vec<String>,
        disabled: bool,
    }

    let mut repos = Vec::new();
    let mut mcps: std::collections::BTreeMap<String, PendingMcp> =
        std::collections::BTreeMap::new();
    let mut current_mcp: Option<String> = None;

    for raw_line in text.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(header) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            let header = header.trim();
            current_mcp = None;
            if let Some(rest) = header.strip_prefix("mcp_servers.") {
                let server = unquote_toml_key(rest.split('.').next().unwrap_or(rest));
                if !server.is_empty() && !rest.contains(".env") {
                    current_mcp = Some(server.clone());
                    mcps.entry(server).or_default();
                }
            } else if let Some(rest) = header.strip_prefix("projects.") {
                let proj = unquote_toml_key(rest);
                if !proj.is_empty() {
                    repos.push(proj);
                }
            }
            continue;
        }
        let Some(ref server) = current_mcp else {
            continue;
        };
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        let entry = mcps.entry(server.clone()).or_default();
        match key {
            "command" => entry.command = parse_toml_string(val),
            "url" => entry.url = parse_toml_string(val),
            "args" => entry.args = parse_toml_string_array(val),
            "enabled" if val == "false" => entry.disabled = true,
            "disabled" if val == "true" => entry.disabled = true,
            _ => {}
        }
    }

    let entries = mcps
        .into_iter()
        .filter_map(|(name, spec)| {
            if spec.disabled {
                return None;
            }
            let command = spec.command.or(spec.url)?;
            Some(ImportedMcpEntry {
                name,
                command: dc_redact::redact_secrets(&command),
                args: spec
                    .args
                    .into_iter()
                    .map(|a| dc_redact::redact_secrets(&a))
                    .collect(),
                source: "codex".to_owned(),
            })
        })
        .collect();
    (repos, entries)
}

fn scan_conductor_toml(path: &Path, acc: &mut Accumulator) {
    acc.record_source(path);
    let text = match read_bounded(path) {
        Ok(t) => t,
        Err(e) => {
            acc.warnings.push(e);
            return;
        }
    };
    let base_dir = conductor_base_dir(path);
    if let Some(repo_root) = base_dir.filter(|d| d.join(".git").exists()) {
        acc.push_resolved_repo(repo_root, None, "conductor", None);
    }
    let (repos, mcps) = parse_conductor_toml(&text);
    for (raw_path, group) in repos {
        if let Some(resolved) = normalize_repo_path(&raw_path, base_dir) {
            acc.push_resolved_repo(&resolved, None, "conductor", group.as_deref());
        }
    }
    for m in mcps {
        acc.push_mcp(&m.name, &m.command, m.args, "conductor");
    }
}

fn conductor_base_dir(config_path: &Path) -> Option<&Path> {
    let parent = config_path.parent()?;
    if parent.file_name().and_then(|n| n.to_str()) == Some(".conductor") {
        parent.parent()
    } else {
        Some(parent)
    }
}

/// Parses Conductor `settings.toml` / `settings.local.toml` read-only for
/// repository entries and `[mcp_servers.<name>]` / `[mcpServers.<name>]` tables.
pub fn parse_conductor_toml(text: &str) -> (Vec<(String, Option<String>)>, Vec<ImportedMcpEntry>) {
    #[derive(Default)]
    struct PendingMcp {
        command: Option<String>,
        url: Option<String>,
        args: Vec<String>,
        disabled: bool,
    }

    enum Section {
        Top,
        Mcp(String),
        Workspace(String),
        Other,
    }

    let mut repos: Vec<(String, Option<String>)> = Vec::new();
    let mut mcps: std::collections::BTreeMap<String, PendingMcp> =
        std::collections::BTreeMap::new();
    let mut section = Section::Top;

    for raw_line in text.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(header) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            let header = header.trim().trim_matches(|c| c == '[' || c == ']').trim();
            section = Section::Other;
            if let Some(rest) = header
                .strip_prefix("mcp_servers.")
                .or_else(|| header.strip_prefix("mcpServers."))
                .or_else(|| header.strip_prefix("mcp."))
            {
                let server = unquote_toml_key(rest.split('.').next().unwrap_or(rest));
                if !server.is_empty() && !rest.contains(".env") {
                    mcps.entry(server.clone()).or_default();
                    section = Section::Mcp(server);
                }
            } else if let Some(rest) = header
                .strip_prefix("projects.")
                .or_else(|| header.strip_prefix("repositories."))
                .or_else(|| header.strip_prefix("repos."))
            {
                let proj = unquote_toml_key(rest);
                if !proj.is_empty() {
                    repos.push((proj, None));
                }
            } else if let Some(rest) = header.strip_prefix("workspaces.") {
                let ws_name = unquote_toml_key(rest.split('.').next().unwrap_or(rest));
                if !ws_name.is_empty() {
                    section = Section::Workspace(ws_name);
                }
            }
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match &section {
            Section::Mcp(server) => {
                let entry = mcps.entry(server.clone()).or_default();
                match key {
                    "command" => entry.command = parse_toml_string(val),
                    "url" => entry.url = parse_toml_string(val),
                    "args" => entry.args = parse_toml_string_array(val),
                    "enabled" if val == "false" => entry.disabled = true,
                    "disabled" if val == "true" => entry.disabled = true,
                    _ => {}
                }
            }
            Section::Workspace(ws_name) => match key {
                "path" | "root" | "repoPath" | "repo_path" => {
                    if let Some(p) = parse_toml_string(val) {
                        repos.push((p, Some(ws_name.clone())));
                    }
                }
                "repositories" | "repos" | "projects" | "folders" => {
                    for p in parse_toml_string_array(val) {
                        repos.push((p, Some(ws_name.clone())));
                    }
                }
                _ => {}
            },
            Section::Top | Section::Other => match key {
                "repositories" | "repos" | "projects" | "workspace_roots" | "workspaces" => {
                    for p in parse_toml_string_array(val) {
                        repos.push((p, None));
                    }
                }
                _ => {}
            },
        }
    }

    let entries = mcps
        .into_iter()
        .filter_map(|(name, spec)| {
            if spec.disabled {
                return None;
            }
            let command = spec.command.or(spec.url)?;
            Some(ImportedMcpEntry {
                name,
                command: dc_redact::redact_secrets(&command),
                args: spec
                    .args
                    .into_iter()
                    .map(|a| dc_redact::redact_secrets(&a))
                    .collect(),
                source: "conductor".to_owned(),
            })
        })
        .collect();
    (repos, entries)
}

fn scan_conductor_json(path: &Path, acc: &mut Accumulator) {
    acc.record_source(path);
    let text = match read_bounded(path) {
        Ok(t) => t,
        Err(e) => {
            acc.warnings.push(e);
            return;
        }
    };
    let val: Value = match serde_json::from_str(&strip_jsonc(&text)) {
        Ok(v) => v,
        Err(e) => {
            acc.warnings
                .push(format!("Could not parse {}: {e}", path.display()));
            return;
        }
    };
    let base_dir = path.parent();
    if let Some(repo_root) = base_dir.filter(|d| d.join(".git").exists()) {
        acc.push_resolved_repo(repo_root, None, "conductor", None);
    }

    extract_mcp_servers_map(&val, "conductor", acc);
    if let Some(servers) = val.get("mcp_servers").and_then(Value::as_object) {
        for (name, spec) in servers {
            if spec.get("disabled").and_then(Value::as_bool) == Some(true)
                || spec.get("enabled").and_then(Value::as_bool) == Some(false)
            {
                continue;
            }
            let command = spec
                .get("command")
                .and_then(Value::as_str)
                .or_else(|| spec.get("url").and_then(Value::as_str))
                .unwrap_or_default();
            let args = spec
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            acc.push_mcp(name, command, args, "conductor");
        }
    }

    let default_group = val
        .get("workspaceName")
        .or_else(|| val.get("name"))
        .and_then(Value::as_str);

    for key in ["repositories", "repos", "projects", "workspaces", "folders"] {
        if let Some(arr) = val.get(key).and_then(Value::as_array) {
            for item in arr {
                match item {
                    Value::String(s) => {
                        if let Some(resolved) = normalize_repo_path(s, base_dir) {
                            acc.push_resolved_repo(&resolved, None, "conductor", default_group);
                        }
                    }
                    Value::Object(obj) => {
                        let raw = obj
                            .get("path")
                            .or_else(|| obj.get("repoPath"))
                            .or_else(|| obj.get("root"))
                            .and_then(Value::as_str);
                        let name = obj.get("name").and_then(Value::as_str);
                        let group = obj.get("group").and_then(Value::as_str).or(default_group);
                        if let Some(raw) = raw {
                            if let Some(resolved) = normalize_repo_path(raw, base_dir) {
                                acc.push_resolved_repo(&resolved, name, "conductor", group);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return &line[..idx],
                _ => {}
            }
        }
    }
    line
}

fn unquote_toml_key(raw: &str) -> String {
    let trimmed = raw.trim();
    parse_toml_string(trimmed).unwrap_or_else(|| trimmed.to_owned())
}

fn parse_toml_string(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        serde_json::from_str::<String>(s).ok()
    } else {
        s.strip_prefix('\'')
            .and_then(|rest| rest.strip_suffix('\''))
            .map(str::to_owned)
    }
}

fn parse_toml_string_array(raw: &str) -> Vec<String> {
    let s = raw.trim();
    let Some(inner) = s.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    for ch in inner.chars() {
        match in_quote {
            Some(q) => {
                if escaped {
                    cur.push(ch);
                    escaped = false;
                } else if q == '"' && ch == '\\' {
                    cur.push(ch);
                    escaped = true;
                } else if ch == q {
                    cur.push(ch);
                    if let Some(parsed) = parse_toml_string(&cur) {
                        out.push(parsed);
                    }
                    cur.clear();
                    in_quote = None;
                } else {
                    cur.push(ch);
                }
            }
            None => {
                if ch == '"' || ch == '\'' {
                    in_quote = Some(ch);
                    cur.clear();
                    cur.push(ch);
                }
            }
        }
    }
    out
}

/// Strips `//` line comments, `/* ... */` block comments, and trailing commas
/// from JSONC while leaving string literals (e.g. `https://...`) intact.
pub fn strip_jsonc(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < bytes.len() {
        if in_string {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += ch.len_utf8();
            continue;
        }

        if bytes[i] == b'"' {
            in_string = true;
            out.push('"');
            i += 1;
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == b',' {
            // Look ahead past whitespace/comments for `}` or `]`.
            let mut j = i + 1;
            let mut trailing = false;
            while j < bytes.len() {
                if bytes[j].is_ascii_whitespace() {
                    j += 1;
                } else if bytes[j] == b'/' && j + 1 < bytes.len() && bytes[j + 1] == b'/' {
                    j += 2;
                    while j < bytes.len() && bytes[j] != b'\n' {
                        j += 1;
                    }
                } else if bytes[j] == b'/' && j + 1 < bytes.len() && bytes[j + 1] == b'*' {
                    j += 2;
                    while j + 1 < bytes.len() && !(bytes[j] == b'*' && bytes[j + 1] == b'/') {
                        j += 1;
                    }
                    j = (j + 2).min(bytes.len());
                } else {
                    trailing = bytes[j] == b'}' || bytes[j] == b']';
                    break;
                }
            }
            if trailing {
                i += 1;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn normalize_repo_path(raw: &str, base_dir: Option<&Path>) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("file://") {
        let url = url::Url::parse(trimmed).ok()?;
        return url.to_file_path().ok();
    }
    if trimmed.contains("://") {
        // Remote VS Code SSH/WSL URIs (`vscode-remote://...`) are not local paths.
        return None;
    }
    let p = PathBuf::from(trimmed);
    if p.is_absolute() {
        Some(p)
    } else if let Some(base) = base_dir {
        Some(clean_lexical_join(base, &p))
    } else {
        Some(p)
    }
}

fn clean_lexical_join(base: &Path, rel: &Path) -> PathBuf {
    let mut out = base.to_path_buf();
    for comp in rel.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_jsonc_handles_comments_trailing_commas_and_urls_in_strings() {
        let jsonc = r#"{
            // top comment
            "folders": [
                { "path": "./repo-a", "name": "Repo A" }, // trailing comma below
            ],
            /* block comment */
            "settings": { "url": "https://example.com/*not-comment*/", },
        }"#;
        let stripped = strip_jsonc(jsonc);
        let val: Value = serde_json::from_str(&stripped).expect("valid JSON after strip");
        assert_eq!(
            val.pointer("/settings/url").and_then(Value::as_str),
            Some("https://example.com/*not-comment*/")
        );
    }

    #[test]
    fn previews_vscode_cursor_gitkraken_claude_and_codex_without_mutating_files() {
        let home = tempfile::tempdir().unwrap();
        let repos = tempfile::tempdir().unwrap();
        let repo_a = repos.path().join("repo-a");
        let repo_b = repos.path().join("repo-b");
        let repo_c = repos.path().join("repo-c");
        std::fs::create_dir_all(&repo_a).unwrap();
        std::fs::create_dir_all(&repo_b).unwrap();
        std::fs::create_dir_all(&repo_c).unwrap();

        // Paths go into JSON/TOML text as quoted, escaped strings: a Windows
        // path holds backslashes, which are escapes in both formats.
        let json_string = |text: &str| serde_json::to_string(text).unwrap();
        let quoted = |path: &Path| json_string(&path.to_string_lossy());

        // 1. VS Code .code-workspace + storage.json
        let ws_file = repos.path().join("team.code-workspace");
        let ws_raw = format!(
            "{{\n  // Team workspace\n  \"folders\": [\n    {{ \"path\": \"./repo-a\", \"name\": \"Alpha\" }},\n    {{ \"path\": {}, }},\n  ],\n}}",
            quoted(&repo_b)
        );
        std::fs::write(&ws_file, &ws_raw).unwrap();

        let vscode_global = home.path().join(".config/Code/User/globalStorage");
        std::fs::create_dir_all(&vscode_global).unwrap();
        let vscode_storage = format!(
            r#"{{ "openedPathsList": {{ "workspaces3": [{}] }} }}"#,
            // `file:///C:/...` on Windows, `file:///tmp/...` elsewhere.
            json_string(url::Url::from_file_path(&ws_file).unwrap().as_str())
        );
        std::fs::write(vscode_global.join("storage.json"), &vscode_storage).unwrap();

        // 2. Cursor ~/.cursor/mcp.json (must redact secret if embedded, never mutate)
        std::fs::create_dir_all(home.path().join(".cursor")).unwrap();
        let cursor_mcp = r#"{
            "mcpServers": {
                "waylode": { "command": "waylode-mcp", "args": ["--stdio"], "env": { "API_KEY": "sk-proj-secret1234567890abcdef" } },
                "disabled-srv": { "command": "nope", "disabled": true }
            }
        }"#;
        std::fs::write(home.path().join(".cursor/mcp.json"), cursor_mcp).unwrap();

        // 3. GitKraken recent repo profile
        let gk_profile = home.path().join(".gitkraken/profiles/work");
        std::fs::create_dir_all(&gk_profile).unwrap();
        let gk_cfg = format!(
            r#"{{ "profileName": "Work", "recentRepos": [{}, {{ "path": {} }}] }}"#,
            quoted(&repo_b),
            quoted(&repo_c)
        );
        std::fs::write(gk_profile.join("config"), &gk_cfg).unwrap();

        // 4. Claude Code ~/.claude.json
        let claude_cfg = format!(
            r#"{{
                "mcpServers": {{ "devmap": {{ "command": "devmap", "args": ["mcp"] }} }},
                "projects": {{
                    {}: {{ "mcpServers": {{ "local": {{ "command": "node", "args": ["srv.js"] }} }} }}
                }}
            }}"#,
            quoted(&repo_a)
        );
        std::fs::write(home.path().join(".claude.json"), &claude_cfg).unwrap();

        // 5. Codex ~/.codex/config.toml
        std::fs::create_dir_all(home.path().join(".codex")).unwrap();
        let codex_cfg = format!(
            "[projects.{}]\ntrust_level = \"trusted\"\n\n[mcp_servers.waylode]\ncommand = \"waylode-mcp\"\nargs = [\"--read-only\"]\n",
            quoted(&repo_c)
        );
        std::fs::write(home.path().join(".codex/config.toml"), &codex_cfg).unwrap();

        let preview = preview_workspace_imports_with_roots(
            Some(home.path()),
            None,
            ImportSourceFilter::All,
            None,
        )
        .unwrap();

        assert!(preview.warnings.is_empty(), "{:?}", preview.warnings);
        assert!(
            preview.repositories.iter().any(|r| r.source == "vscode"
                && r.group.as_deref() == Some("team")
                && r.name == "Alpha"
                && r.exists),
            "{:?}",
            preview.repositories
        );
        assert!(
            preview.repositories.iter().any(|r| r.source == "gitkraken"
                && r.group.as_deref() == Some("Work")
                && r.path == repo_c.to_string_lossy()),
            "{:?}",
            preview.repositories
        );
        assert!(
            preview
                .repositories
                .iter()
                .any(|r| r.source == "claude_code" && r.path == repo_a.to_string_lossy()),
            "{:?}",
            preview.repositories
        );
        assert!(
            preview
                .repositories
                .iter()
                .any(|r| r.source == "codex" && r.path == repo_c.to_string_lossy()),
            "{:?}",
            preview.repositories
        );

        assert!(
            preview
                .mcp_servers
                .iter()
                .any(|m| m.source == "cursor" && m.name == "waylode" && m.command == "waylode-mcp"),
            "{:?}",
            preview.mcp_servers
        );
        assert!(
            !preview.mcp_servers.iter().any(|m| m.name == "disabled-srv"),
            "disabled servers must be excluded"
        );
        assert!(
            preview
                .mcp_servers
                .iter()
                .any(|m| m.source == "claude_code" && m.name == "devmap"),
            "{:?}",
            preview.mcp_servers
        );
        assert!(
            preview.mcp_servers.iter().any(|m| m.source == "codex"
                && m.name == "waylode"
                && m.args == vec!["--read-only"]),
            "{:?}",
            preview.mcp_servers
        );

        // Non-destructive proof: external files remained byte-identical.
        assert_eq!(std::fs::read_to_string(&ws_file).unwrap(), ws_raw);
        assert_eq!(
            std::fs::read_to_string(home.path().join(".cursor/mcp.json")).unwrap(),
            cursor_mcp
        );
        assert_eq!(
            std::fs::read_to_string(home.path().join(".codex/config.toml")).unwrap(),
            codex_cfg
        );
    }

    #[test]
    fn custom_code_workspace_preview_and_filter_validation() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("custom.code-workspace");
        std::fs::write(&ws, r#"{ "folders": [{ "path": "missing-repo" }] }"#).unwrap();

        let preview =
            preview_workspace_imports_with_roots(None, None, ImportSourceFilter::All, Some(&ws))
                .unwrap();
        assert_eq!(preview.repositories.len(), 1);
        assert!(!preview.repositories[0].exists);
        assert_eq!(preview.repositories[0].group.as_deref(), Some("custom"));

        assert!(ImportSourceFilter::parse(Some("unknown_ide")).is_err());
        assert_eq!(
            ImportSourceFilter::parse(Some("conductor")).unwrap(),
            ImportSourceFilter::Conductor
        );
    }

    #[test]
    fn previews_conductor_home_and_custom_paths_without_mutating_files() {
        let home = tempfile::tempdir().unwrap();
        let repos = tempfile::tempdir().unwrap();
        let repo_a = repos.path().join("svc-api");
        let repo_b = repos.path().join("svc-web");
        std::fs::create_dir_all(repo_a.join(".git")).unwrap();
        std::fs::create_dir_all(&repo_b).unwrap();

        let quoted = |path: &Path| serde_json::to_string(&path.to_string_lossy()).unwrap();

        // 1. ~/.conductor/settings.toml
        std::fs::create_dir_all(home.path().join(".conductor")).unwrap();
        let home_toml = format!(
            "[workspaces.backend]\npath = {}\n\n[mcp_servers.waylode]\ncommand = \"waylode-mcp\"\nargs = [\"--stdio\"]\n",
            quoted(&repo_a)
        );
        std::fs::write(home.path().join(".conductor/settings.toml"), &home_toml).unwrap();

        let home_preview = preview_workspace_imports_with_roots(
            Some(home.path()),
            None,
            ImportSourceFilter::Conductor,
            None,
        )
        .unwrap();
        assert!(
            home_preview.warnings.is_empty(),
            "{:?}",
            home_preview.warnings
        );
        assert!(
            home_preview
                .repositories
                .iter()
                .any(|r| r.source == "conductor"
                    && r.group.as_deref() == Some("backend")
                    && r.path == repo_a.to_string_lossy()
                    && r.exists),
            "{:?}",
            home_preview.repositories
        );
        assert!(
            home_preview
                .mcp_servers
                .iter()
                .any(|m| m.source == "conductor"
                    && m.name == "waylode"
                    && m.command == "waylode-mcp"),
            "{:?}",
            home_preview.mcp_servers
        );

        // 2. Custom path directory with .conductor/settings.local.toml and conductor.json
        std::fs::create_dir_all(repo_a.join(".conductor")).unwrap();
        let local_toml = "[mcp_servers.local_devmap]\ncommand = \"devmap\"\nargs = [\"mcp\"]\n";
        std::fs::write(repo_a.join(".conductor/settings.local.toml"), local_toml).unwrap();

        let conductor_json = format!(
            r#"{{
                "workspaceName": "Conductor Suite",
                "repositories": [{{ "path": {}, "name": "Web" }}],
                "mcpServers": {{ "linear": {{ "command": "npx", "args": ["-y", "linear-mcp"] }} }}
            }}"#,
            quoted(&repo_b)
        );
        std::fs::write(repo_a.join("conductor.json"), &conductor_json).unwrap();

        let custom_preview = preview_workspace_imports_with_roots(
            None,
            None,
            ImportSourceFilter::Conductor,
            Some(&repo_a),
        )
        .unwrap();
        assert!(
            custom_preview.warnings.is_empty(),
            "{:?}",
            custom_preview.warnings
        );
        assert!(
            custom_preview
                .repositories
                .iter()
                .any(|r| r.source == "conductor"
                    && r.name == "Web"
                    && r.group.as_deref() == Some("Conductor Suite")
                    && r.path == repo_b.to_string_lossy()),
            "{:?}",
            custom_preview.repositories
        );
        assert!(
            custom_preview
                .mcp_servers
                .iter()
                .any(|m| m.source == "conductor" && m.name == "local_devmap"),
            "{:?}",
            custom_preview.mcp_servers
        );
        assert!(
            custom_preview
                .mcp_servers
                .iter()
                .any(|m| m.source == "conductor" && m.name == "linear"),
            "{:?}",
            custom_preview.mcp_servers
        );

        // Non-destructive verification
        assert_eq!(
            std::fs::read_to_string(home.path().join(".conductor/settings.toml")).unwrap(),
            home_toml
        );
        assert_eq!(
            std::fs::read_to_string(repo_a.join("conductor.json")).unwrap(),
            conductor_json
        );
    }

    #[test]
    fn apply_workspace_import_validates_and_persists_mcp_servers() {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().unwrap();
        let cfg_path = dir.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_path)
            .invalidating(crate::tool_config::invalidate_cache);

        let receipt = apply_workspace_import(vec![
            ImportedMcpEntry {
                name: "waylode".into(),
                command: "waylode-mcp".into(),
                args: vec!["--stdio".into()],
                source: "cursor".into(),
            },
            ImportedMcpEntry {
                name: "devmap".into(),
                command: "devmap".into(),
                args: vec!["mcp".into()],
                source: "conductor".into(),
            },
        ])
        .unwrap();

        assert_eq!(receipt.saved_count, 2);
        assert_eq!(receipt.total_count, 2);
        assert_eq!(crate::tool_config::imported_mcp_servers().len(), 2);

        // Rejects shell metacharacters in command
        let bad = apply_workspace_import(vec![ImportedMcpEntry {
            name: "evil".into(),
            command: "sh; rm -rf /".into(),
            args: vec![],
            source: "cursor".into(),
        }]);
        assert!(bad.is_err());
    }
}
