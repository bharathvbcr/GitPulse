//! Importers for migrating repositories, workspace groups, and MCP server
//! entries from VS Code / Cursor (`.code-workspace` JSONC + `~/.cursor/mcp.json`),
//! GitKraken recent profiles, Claude Code (`~/.claude.json`), Codex
//! (`~/.codex/config.toml`), and Conductor (`~/.conductor/settings.toml`,
//! `.conductor/settings.toml`, `.conductor/settings.local.toml`, and
//! `conductor.json`).
//!
//! Preview and dry-run plan paths are strictly read-only. External config
//! writes happen only when the user explicitly confirms the Step 3 dry-run plan
//! via [`cmd_workspace_import_apply`], which checks for symlinks, creates a
//! timestamped backup, and writes atomically.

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
        scan_conductor_root(home, &mut acc);
        // Also inspect discovered repository directories for repo-local
        // `.conductor/settings.toml`, `.conductor/settings.local.toml`, and
        // `conductor.json` files.
        let discovered_roots: Vec<PathBuf> = acc
            .repositories
            .iter()
            .filter(|r| r.exists)
            .map(|r| PathBuf::from(&r.path))
            .collect();
        for repo_root in discovered_roots {
            scan_conductor_root(&repo_root, &mut acc);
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
        scan_conductor_root(path, acc);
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
    } else if name == "conductor.json" {
        scan_conductor_json(path, acc);
    } else if name == "settings.toml" || name == "settings.local.toml" {
        scan_conductor_toml(path, acc);
    } else if name == "config.toml" {
        scan_codex_toml(path, acc);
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

fn scan_conductor_root(root: &Path, acc: &mut Accumulator) {
    let settings_toml = root.join(".conductor/settings.toml");
    if settings_toml.is_file() {
        scan_conductor_toml(&settings_toml, acc);
    }
    let settings_local_toml = root.join(".conductor/settings.local.toml");
    if settings_local_toml.is_file() {
        scan_conductor_toml(&settings_local_toml, acc);
    }
    let conductor_json = root.join("conductor.json");
    if conductor_json.is_file() {
        scan_conductor_json(&conductor_json, acc);
    }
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
    extract_mcp_servers_map(&val, "conductor", acc);
    let base_dir = path.parent();
    let default_group = val
        .get("workspace")
        .or_else(|| val.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    for key in ["repositories", "repos", "workspaces", "folders"] {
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
                            .or_else(|| obj.get("uri"))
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

fn scan_conductor_toml(path: &Path, acc: &mut Accumulator) {
    acc.record_source(path);
    let text = match read_bounded(path) {
        Ok(t) => t,
        Err(e) => {
            acc.warnings.push(e);
            return;
        }
    };
    let base_dir = path.parent().and_then(|p| {
        if p.file_name().and_then(|n| n.to_str()) == Some(".conductor") {
            p.parent()
        } else {
            Some(p)
        }
    });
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

/// Parses Conductor TOML settings (`~/.conductor/settings.toml`,
/// `.conductor/settings.toml`, `.conductor/settings.local.toml`) for
/// `[mcp_servers.<name>]` / `[mcpServers.<name>]` tables, workspace/project
/// paths, and `repositories`/`repos` arrays.
pub fn parse_conductor_toml(text: &str) -> (Vec<(String, Option<String>)>, Vec<ImportedMcpEntry>) {
    #[derive(Default)]
    struct PendingMcp {
        command: Option<String>,
        url: Option<String>,
        args: Vec<String>,
        disabled: bool,
    }

    enum Section {
        Root,
        Mcp(String),
        Workspace(String),
        Other,
    }

    let mut repos: Vec<(String, Option<String>)> = Vec::new();
    let mut mcps: std::collections::BTreeMap<String, PendingMcp> =
        std::collections::BTreeMap::new();
    let mut section = Section::Root;

    for raw_line in text.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(header) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            let header = header.trim().trim_matches(|c| c == '[' || c == ']');
            if let Some(rest) = header
                .strip_prefix("mcp_servers.")
                .or_else(|| header.strip_prefix("mcpServers."))
            {
                let server = unquote_toml_key(rest.split('.').next().unwrap_or(rest));
                if !server.is_empty() && !rest.contains(".env") {
                    mcps.entry(server.clone()).or_default();
                    section = Section::Mcp(server);
                } else {
                    section = Section::Other;
                }
            } else if let Some(rest) = header
                .strip_prefix("projects.")
                .or_else(|| header.strip_prefix("repositories."))
            {
                let proj = unquote_toml_key(rest);
                if !proj.is_empty() {
                    repos.push((proj, None));
                }
                section = Section::Other;
            } else if let Some(rest) = header.strip_prefix("workspaces.") {
                let ws_name = unquote_toml_key(rest.split('.').next().unwrap_or(rest));
                section = if ws_name.is_empty() {
                    Section::Other
                } else {
                    Section::Workspace(ws_name)
                };
            } else {
                section = Section::Other;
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
                "path" | "root" | "repo_path" => {
                    if let Some(p) = parse_toml_string(val) {
                        repos.push((p, Some(ws_name.clone())));
                    }
                }
                "repositories" | "repos" | "folders" => {
                    for p in parse_toml_string_array(val) {
                        repos.push((p, Some(ws_name.clone())));
                    }
                }
                _ => {}
            },
            Section::Root | Section::Other => {
                if matches!(key, "repositories" | "repos" | "workspace_roots") {
                    for p in parse_toml_string_array(val) {
                        repos.push((p, None));
                    }
                }
            }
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

// ---------------------------------------------------------------------------
// Guided Migration Plan & Apply (MCP target sync)
// ---------------------------------------------------------------------------

/// External or local MCP config file targeted by the migration wizard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportTargetKind {
    Waylode,
    ClaudeCode,
    Codex,
    Cursor,
}

impl ImportTargetKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Waylode => "Waylode",
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::Cursor => "Cursor",
        }
    }
}

/// Per-server action computed during the read-only dry-run plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlannedServerAction {
    Add,
    Skip,
    Conflict,
}

/// User-selected conflict resolution strategy for a colliding MCP server name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictResolution {
    #[default]
    Skip,
    Rename,
    Overwrite,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceImportPlanRequest {
    pub mcp_servers: Vec<ImportedMcpEntry>,
    pub targets: Vec<ImportTargetKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedMcpServerItem {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub source: String,
    pub action: PlannedServerAction,
    pub existing_command: Option<String>,
    pub suggested_rename: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetImportPlan {
    pub target: ImportTargetKind,
    pub target_label: String,
    pub config_path: String,
    pub exists: bool,
    pub blocked: bool,
    pub warning: Option<String>,
    pub items: Vec<PlannedMcpServerItem>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceImportPlan {
    pub targets: Vec<TargetImportPlan>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpConflictChoice {
    pub target: ImportTargetKind,
    pub server_name: String,
    pub source: String,
    pub resolution: ConflictResolution,
    pub rename_to: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceImportApplyRequest {
    pub mcp_servers: Vec<ImportedMcpEntry>,
    pub targets: Vec<ImportTargetKind>,
    #[serde(default)]
    pub resolutions: Vec<McpConflictChoice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetApplyResult {
    pub target: ImportTargetKind,
    pub target_label: String,
    pub config_path: String,
    pub backup_path: Option<String>,
    pub added: Vec<String>,
    pub overwritten: Vec<String>,
    pub renamed: Vec<String>,
    pub skipped: Vec<String>,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceImportApplyResult {
    pub targets: Vec<TargetApplyResult>,
    pub warnings: Vec<String>,
}

/// Read-only dry-run plan for syncing selected MCP servers into Waylode and
/// external agent config files (`tools.json`, `~/.claude.json`,
/// `~/.codex/config.toml`, `~/.cursor/mcp.json`). Never writes to disk.
#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_workspace_import_plan(
    request: WorkspaceImportPlanRequest,
) -> Result<WorkspaceImportPlan, IpcError> {
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_workspace_import_plan"), move || {
            plan_workspace_import(&request)
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("workspace import plan task failed: {e}")))?
}

/// Applies a user-confirmed MCP migration plan atomically, creating timestamped
/// backups before modifying any existing config file and refusing symlinks.
#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_workspace_import_apply(
    request: WorkspaceImportApplyRequest,
) -> Result<WorkspaceImportApplyResult, IpcError> {
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_workspace_import_apply"), move || {
            apply_workspace_import(&request)
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("workspace import apply task failed: {e}")))?
}

pub fn plan_workspace_import(
    request: &WorkspaceImportPlanRequest,
) -> Result<WorkspaceImportPlan, CommandError> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let tools_json = crate::tool_config::config_path().ok();
    plan_workspace_import_with_roots(home.as_deref(), tools_json.as_deref(), request)
}

pub fn apply_workspace_import(
    request: &WorkspaceImportApplyRequest,
) -> Result<WorkspaceImportApplyResult, CommandError> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let tools_json = crate::tool_config::config_path().ok();
    apply_workspace_import_with_roots(home.as_deref(), tools_json.as_deref(), request)
}

fn resolve_target_path(
    target: ImportTargetKind,
    home: Option<&Path>,
    tools_json: Option<&Path>,
) -> Result<PathBuf, String> {
    match target {
        ImportTargetKind::Waylode => tools_json
            .map(Path::to_path_buf)
            .ok_or_else(|| "Waylode tools.json path is unavailable".to_owned()),
        ImportTargetKind::ClaudeCode => home
            .map(|h| h.join(".claude.json"))
            .ok_or_else(|| "Home directory is unavailable for ~/.claude.json".to_owned()),
        ImportTargetKind::Codex => home
            .map(|h| h.join(".codex/config.toml"))
            .ok_or_else(|| "Home directory is unavailable for ~/.codex/config.toml".to_owned()),
        ImportTargetKind::Cursor => home
            .map(|h| h.join(".cursor/mcp.json"))
            .ok_or_else(|| "Home directory is unavailable for ~/.cursor/mcp.json".to_owned()),
    }
}

/// Read-only non-symlink parent check modeled on `agent_connect::ensure_non_symlink_parent`.
fn check_non_symlink_parent(path: &Path) -> Result<(), String> {
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(());
    };
    match std::fs::symlink_metadata(parent) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to write under symlinked directory {}",
                    parent.display()
                ));
            }
            if !meta.is_dir() {
                return Err(format!("{} is not a directory", parent.display()));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => check_non_symlink_parent(parent),
        Err(e) => Err(format!("could not inspect {}: {e}", parent.display())),
    }
}

/// Ensures missing parent directories exist while refusing symlinked parents.
fn ensure_non_symlink_parent(path: &Path) -> Result<(), String> {
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(());
    };
    match std::fs::symlink_metadata(parent) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to write under symlinked directory {}",
                    parent.display()
                ));
            }
            if !meta.is_dir() {
                return Err(format!("{} is not a directory", parent.display()));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            ensure_non_symlink_parent(parent)?;
            std::fs::create_dir(parent)
                .map_err(|err| format!("could not create {}: {err}", parent.display()))
        }
        Err(e) => Err(format!("could not inspect {}: {e}", parent.display())),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExistingMcpServer {
    command: String,
    args: Vec<String>,
}

enum TargetInspection {
    Ready {
        exists: bool,
        servers: std::collections::BTreeMap<String, ExistingMcpServer>,
    },
    Blocked {
        exists: bool,
        warning: String,
    },
}

fn inspect_target_config(target: ImportTargetKind, path: &Path) -> TargetInspection {
    if let Err(err) = check_non_symlink_parent(path) {
        return TargetInspection::Blocked {
            exists: false,
            warning: err,
        };
    }
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return TargetInspection::Ready {
                exists: false,
                servers: std::collections::BTreeMap::new(),
            };
        }
        Err(e) => {
            return TargetInspection::Blocked {
                exists: false,
                warning: format!("Could not inspect {}: {e}", path.display()),
            };
        }
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return TargetInspection::Blocked {
                    exists: true,
                    warning: format!("{} is a symlink; refusing to modify", path.display()),
                };
            }
            if !meta.is_file() {
                return TargetInspection::Blocked {
                    exists: true,
                    warning: format!("{} is not a regular file", path.display()),
                };
            }
        }
    }

    let raw = match read_bounded(path) {
        Ok(text) => text,
        Err(err) => {
            return TargetInspection::Blocked {
                exists: true,
                warning: err,
            };
        }
    };

    match target {
        ImportTargetKind::Codex => {
            let (_repos, mcps) = parse_codex_toml(&raw);
            let mut map = std::collections::BTreeMap::new();
            for m in mcps {
                map.insert(
                    m.name,
                    ExistingMcpServer {
                        command: m.command,
                        args: m.args,
                    },
                );
            }
            TargetInspection::Ready {
                exists: true,
                servers: map,
            }
        }
        ImportTargetKind::Waylode | ImportTargetKind::ClaudeCode | ImportTargetKind::Cursor => {
            let val: Value = match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    return TargetInspection::Blocked {
                        exists: true,
                        warning: format!("{} is not valid JSON: {e}", path.display()),
                    };
                }
            };
            let Some(root) = val.as_object() else {
                return TargetInspection::Blocked {
                    exists: true,
                    warning: format!("{} is not a JSON object", path.display()),
                };
            };
            let mut map = std::collections::BTreeMap::new();
            if let Some(servers_val) = root.get("mcpServers") {
                let Some(servers) = servers_val.as_object() else {
                    return TargetInspection::Blocked {
                        exists: true,
                        warning: format!("{} has a non-object `mcpServers` field", path.display()),
                    };
                };
                for (name, spec) in servers {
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
                                .map(dc_redact::redact_secrets)
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    map.insert(
                        name.clone(),
                        ExistingMcpServer {
                            command: dc_redact::redact_secrets(command),
                            args,
                        },
                    );
                }
            }
            TargetInspection::Ready {
                exists: true,
                servers: map,
            }
        }
    }
}

fn sanitize_mcp_entry(entry: &ImportedMcpEntry) -> Option<ImportedMcpEntry> {
    let name = entry.name.trim();
    let command = dc_redact::redact_secrets(entry.command.trim());
    if name.is_empty() || command.is_empty() {
        return None;
    }
    let args = entry
        .args
        .iter()
        .map(|a| dc_redact::redact_secrets(a))
        .collect();
    Some(ImportedMcpEntry {
        name: name.to_owned(),
        command,
        args,
        source: entry.source.trim().to_owned(),
    })
}

fn unique_rename(base: &str, source: &str, taken: &BTreeSet<String>) -> String {
    let clean_source: String = source
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let clean_source = clean_source.trim_matches('-');
    if !clean_source.is_empty() {
        let candidate = format!("{base}-{clean_source}");
        if !taken.contains(&candidate) {
            return candidate;
        }
    }
    for n in 2..1000 {
        let candidate = format!("{base}-{n}");
        if !taken.contains(&candidate) {
            return candidate;
        }
    }
    format!("{base}-imported")
}

fn sanitize_custom_rename(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed
            .chars()
            .any(|c| c.is_control() || c == '"' || c == '\'')
    {
        return None;
    }
    Some(trimmed.to_owned())
}

pub fn plan_workspace_import_with_roots(
    home: Option<&Path>,
    tools_json: Option<&Path>,
    request: &WorkspaceImportPlanRequest,
) -> Result<WorkspaceImportPlan, CommandError> {
    let sanitized_servers: Vec<ImportedMcpEntry> = request
        .mcp_servers
        .iter()
        .filter_map(sanitize_mcp_entry)
        .collect();

    let mut seen_targets = BTreeSet::new();
    let mut plan = WorkspaceImportPlan::default();

    for &target in &request.targets {
        if !seen_targets.insert(target) {
            continue;
        }
        let path = match resolve_target_path(target, home, tools_json) {
            Ok(p) => p,
            Err(err) => {
                plan.warnings.push(err.clone());
                plan.targets.push(TargetImportPlan {
                    target,
                    target_label: target.label().to_owned(),
                    config_path: String::new(),
                    exists: false,
                    blocked: true,
                    warning: Some(err),
                    items: Vec::new(),
                });
                continue;
            }
        };

        let config_path = path.display().to_string();
        match inspect_target_config(target, &path) {
            TargetInspection::Blocked { exists, warning } => {
                plan.warnings.push(warning.clone());
                let items = sanitized_servers
                    .iter()
                    .map(|srv| PlannedMcpServerItem {
                        name: srv.name.clone(),
                        command: srv.command.clone(),
                        args: srv.args.clone(),
                        source: srv.source.clone(),
                        action: PlannedServerAction::Skip,
                        existing_command: None,
                        suggested_rename: None,
                        reason: Some(warning.clone()),
                    })
                    .collect();
                plan.targets.push(TargetImportPlan {
                    target,
                    target_label: target.label().to_owned(),
                    config_path,
                    exists,
                    blocked: true,
                    warning: Some(warning),
                    items,
                });
            }
            TargetInspection::Ready { exists, servers } => {
                let mut taken: BTreeSet<String> = servers.keys().cloned().collect();
                let mut planned_batch: std::collections::BTreeMap<String, ExistingMcpServer> =
                    servers;
                let mut items = Vec::with_capacity(sanitized_servers.len());

                for srv in &sanitized_servers {
                    if let Some(existing) = planned_batch.get(&srv.name) {
                        if existing.command == srv.command && existing.args == srv.args {
                            items.push(PlannedMcpServerItem {
                                name: srv.name.clone(),
                                command: srv.command.clone(),
                                args: srv.args.clone(),
                                source: srv.source.clone(),
                                action: PlannedServerAction::Skip,
                                existing_command: Some(existing.command.clone()),
                                suggested_rename: None,
                                reason: Some(
                                    "Already configured with matching command and arguments"
                                        .to_owned(),
                                ),
                            });
                        } else {
                            let suggested = unique_rename(&srv.name, &srv.source, &taken);
                            taken.insert(suggested.clone());
                            items.push(PlannedMcpServerItem {
                                name: srv.name.clone(),
                                command: srv.command.clone(),
                                args: srv.args.clone(),
                                source: srv.source.clone(),
                                action: PlannedServerAction::Conflict,
                                existing_command: Some(existing.command.clone()),
                                suggested_rename: Some(suggested),
                                reason: Some(
                                    "An MCP server with this name already exists with a different command"
                                        .to_owned(),
                                ),
                            });
                        }
                    } else {
                        taken.insert(srv.name.clone());
                        planned_batch.insert(
                            srv.name.clone(),
                            ExistingMcpServer {
                                command: srv.command.clone(),
                                args: srv.args.clone(),
                            },
                        );
                        items.push(PlannedMcpServerItem {
                            name: srv.name.clone(),
                            command: srv.command.clone(),
                            args: srv.args.clone(),
                            source: srv.source.clone(),
                            action: PlannedServerAction::Add,
                            existing_command: None,
                            suggested_rename: None,
                            reason: None,
                        });
                    }
                }

                plan.targets.push(TargetImportPlan {
                    target,
                    target_label: target.label().to_owned(),
                    config_path,
                    exists,
                    blocked: false,
                    warning: None,
                    items,
                });
            }
        }
    }

    Ok(plan)
}

fn create_timestamped_backup(path: &Path) -> Result<PathBuf, String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("could not inspect {} for backup: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "refusing to back up non-regular file {}",
            path.display()
        ));
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut candidate = parent.join(format!("{file_name}.waylode-backup-{ts}"));
    let mut suffix = 1u32;
    while candidate.exists() {
        candidate = parent.join(format!("{file_name}.waylode-backup-{ts}-{suffix}"));
        suffix += 1;
    }
    std::fs::copy(path, &candidate)
        .map_err(|e| format!("could not create backup {}: {e}", candidate.display()))?;
    Ok(candidate)
}

fn write_text_atomic(path: &Path, text: &str) -> Result<(), String> {
    ensure_non_symlink_parent(path)?;
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!(
                "refusing to overwrite non-regular entry at {}",
                path.display()
            ));
        }
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let tmp = parent.join(format!(".{file_name}.waylode-tmp-{}", std::process::id()));
    std::fs::write(&tmp, text.as_bytes())
        .map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("could not replace {}: {e}", path.display())
    })
}

fn mcp_entry_to_json_value(entry: &ImportedMcpEntry) -> Value {
    let mut obj = serde_json::Map::new();
    if entry.command.starts_with("http://") || entry.command.starts_with("https://") {
        obj.insert("url".to_owned(), Value::String(entry.command.clone()));
    } else {
        obj.insert("command".to_owned(), Value::String(entry.command.clone()));
    }
    if !entry.args.is_empty() {
        obj.insert(
            "args".to_owned(),
            Value::Array(entry.args.iter().cloned().map(Value::String).collect()),
        );
    }
    Value::Object(obj)
}

fn format_toml_key(name: &str) -> String {
    let bare_ok = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if bare_ok {
        name.to_owned()
    } else {
        serde_json::to_string(name).unwrap_or_else(|_| format!("\"{name}\""))
    }
}

fn format_codex_mcp_section(name: &str, entry: &ImportedMcpEntry) -> String {
    let mut out = String::new();
    out.push_str(&format!("[mcp_servers.{}]\n", format_toml_key(name)));
    let field = if entry.command.starts_with("http://") || entry.command.starts_with("https://") {
        "url"
    } else {
        "command"
    };
    let quoted_cmd =
        serde_json::to_string(&entry.command).unwrap_or_else(|_| format!("\"{}\"", entry.command));
    out.push_str(&format!("{field} = {quoted_cmd}\n"));
    if !entry.args.is_empty() {
        let quoted_args: Vec<String> = entry
            .args
            .iter()
            .map(|a| serde_json::to_string(a).unwrap_or_else(|_| format!("\"{a}\"")))
            .collect();
        out.push_str(&format!("args = [{}]\n", quoted_args.join(", ")));
    }
    out
}

/// Patches a Codex `config.toml` string while preserving unrelated sections,
/// keys, and comments. Existing `[mcp_servers.<name>]` sections matching a
/// write are replaced in-place; new servers are appended cleanly.
fn patch_codex_toml(existing: &str, writes: &[(String, ImportedMcpEntry)]) -> String {
    let write_map: std::collections::BTreeMap<&str, &ImportedMcpEntry> = writes
        .iter()
        .map(|(name, entry)| (name.as_str(), entry))
        .collect();
    let mut replaced: BTreeSet<String> = BTreeSet::new();
    let mut out_lines: Vec<String> = Vec::new();
    let mut skipping_section = false;

    for raw_line in existing.lines() {
        let trimmed = strip_toml_comment(raw_line).trim();
        if let Some(header) = trimmed
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            let header = header.trim();
            skipping_section = false;
            if let Some(rest) = header.strip_prefix("mcp_servers.") {
                if !rest.contains('.') || rest.starts_with('"') || rest.starts_with('\'') {
                    let server = unquote_toml_key(rest);
                    if let Some(entry) = write_map.get(server.as_str()) {
                        if replaced.insert(server.clone()) {
                            let block = format_codex_mcp_section(&server, entry);
                            out_lines.push(block.trim_end_matches('\n').to_owned());
                        }
                        skipping_section = true;
                        continue;
                    }
                }
            }
        }
        if !skipping_section {
            out_lines.push(raw_line.to_owned());
        }
    }

    let mut result = out_lines.join("\n");
    if !result.is_empty() && !result.ends_with('\n') {
        result.push('\n');
    }

    for (name, entry) in writes {
        if replaced.contains(name) {
            continue;
        }
        if !result.is_empty() && !result.ends_with("\n\n") {
            result.push('\n');
        }
        result.push_str(&format_codex_mcp_section(name, entry));
    }

    result
}

pub fn apply_workspace_import_with_roots(
    home: Option<&Path>,
    tools_json: Option<&Path>,
    request: &WorkspaceImportApplyRequest,
) -> Result<WorkspaceImportApplyResult, CommandError> {
    let sanitized_servers: Vec<ImportedMcpEntry> = request
        .mcp_servers
        .iter()
        .filter_map(sanitize_mcp_entry)
        .collect();

    let mut seen_targets = BTreeSet::new();
    let mut result = WorkspaceImportApplyResult::default();

    for &target in &request.targets {
        if !seen_targets.insert(target) {
            continue;
        }
        let path = match resolve_target_path(target, home, tools_json) {
            Ok(p) => p,
            Err(err) => {
                result.warnings.push(err.clone());
                result.targets.push(TargetApplyResult {
                    target,
                    target_label: target.label().to_owned(),
                    config_path: String::new(),
                    backup_path: None,
                    added: Vec::new(),
                    overwritten: Vec::new(),
                    renamed: Vec::new(),
                    skipped: Vec::new(),
                    warning: Some(err),
                });
                continue;
            }
        };

        let config_path = path.display().to_string();
        let (exists, existing_servers) = match inspect_target_config(target, &path) {
            TargetInspection::Blocked { warning, .. } => {
                result.warnings.push(warning.clone());
                result.targets.push(TargetApplyResult {
                    target,
                    target_label: target.label().to_owned(),
                    config_path,
                    backup_path: None,
                    added: Vec::new(),
                    overwritten: Vec::new(),
                    renamed: Vec::new(),
                    skipped: sanitized_servers.iter().map(|s| s.name.clone()).collect(),
                    warning: Some(warning),
                });
                continue;
            }
            TargetInspection::Ready { exists, servers } => (exists, servers),
        };

        let mut taken: BTreeSet<String> = existing_servers.keys().cloned().collect();
        let mut live_servers = existing_servers;
        let mut writes: Vec<(String, ImportedMcpEntry)> = Vec::new();
        let mut added = Vec::new();
        let mut overwritten = Vec::new();
        let mut renamed = Vec::new();
        let mut skipped = Vec::new();

        for srv in &sanitized_servers {
            if let Some(existing) = live_servers.get(&srv.name) {
                if existing.command == srv.command && existing.args == srv.args {
                    skipped.push(srv.name.clone());
                    continue;
                }
                let choice = request.resolutions.iter().find(|r| {
                    r.target == target
                        && r.server_name == srv.name
                        && (r.source.is_empty() || r.source == srv.source)
                });
                let resolution = choice
                    .map(|c| c.resolution)
                    .unwrap_or(ConflictResolution::Skip);
                match resolution {
                    ConflictResolution::Skip => {
                        skipped.push(srv.name.clone());
                    }
                    ConflictResolution::Overwrite => {
                        live_servers.insert(
                            srv.name.clone(),
                            ExistingMcpServer {
                                command: srv.command.clone(),
                                args: srv.args.clone(),
                            },
                        );
                        writes.push((srv.name.clone(), srv.clone()));
                        overwritten.push(srv.name.clone());
                    }
                    ConflictResolution::Rename => {
                        let preferred =
                            sanitize_custom_rename(choice.and_then(|c| c.rename_to.as_deref()));
                        let new_name = match preferred {
                            Some(name) if !taken.contains(&name) => name,
                            _ => unique_rename(&srv.name, &srv.source, &taken),
                        };
                        taken.insert(new_name.clone());
                        live_servers.insert(
                            new_name.clone(),
                            ExistingMcpServer {
                                command: srv.command.clone(),
                                args: srv.args.clone(),
                            },
                        );
                        writes.push((new_name.clone(), srv.clone()));
                        renamed.push(new_name);
                    }
                }
            } else {
                taken.insert(srv.name.clone());
                live_servers.insert(
                    srv.name.clone(),
                    ExistingMcpServer {
                        command: srv.command.clone(),
                        args: srv.args.clone(),
                    },
                );
                writes.push((srv.name.clone(), srv.clone()));
                added.push(srv.name.clone());
            }
        }

        if writes.is_empty() {
            result.targets.push(TargetApplyResult {
                target,
                target_label: target.label().to_owned(),
                config_path,
                backup_path: None,
                added,
                overwritten,
                renamed,
                skipped,
                warning: None,
            });
            continue;
        }

        let backup_path = if exists {
            match create_timestamped_backup(&path) {
                Ok(bp) => Some(bp.display().to_string()),
                Err(err) => {
                    result.warnings.push(err.clone());
                    result.targets.push(TargetApplyResult {
                        target,
                        target_label: target.label().to_owned(),
                        config_path,
                        backup_path: None,
                        added: Vec::new(),
                        overwritten: Vec::new(),
                        renamed: Vec::new(),
                        skipped: sanitized_servers.iter().map(|s| s.name.clone()).collect(),
                        warning: Some(err),
                    });
                    continue;
                }
            }
        } else {
            None
        };

        let write_res: Result<(), String> = match target {
            ImportTargetKind::Codex => {
                let existing_text = if exists {
                    read_bounded(&path).unwrap_or_default()
                } else {
                    String::new()
                };
                let patched = patch_codex_toml(&existing_text, &writes);
                write_text_atomic(&path, &patched)
            }
            ImportTargetKind::Waylode | ImportTargetKind::ClaudeCode | ImportTargetKind::Cursor => {
                let mut root = if exists {
                    match read_bounded(&path).and_then(|raw| {
                        serde_json::from_str::<Value>(&raw).map_err(|e| e.to_string())
                    }) {
                        Ok(Value::Object(map)) => map,
                        Ok(_) => {
                            let err = format!("{} is not a JSON object", path.display());
                            result.warnings.push(err.clone());
                            result.targets.push(TargetApplyResult {
                                target,
                                target_label: target.label().to_owned(),
                                config_path,
                                backup_path,
                                added: Vec::new(),
                                overwritten: Vec::new(),
                                renamed: Vec::new(),
                                skipped: sanitized_servers.iter().map(|s| s.name.clone()).collect(),
                                warning: Some(err),
                            });
                            continue;
                        }
                        Err(err) => {
                            result.warnings.push(err.clone());
                            result.targets.push(TargetApplyResult {
                                target,
                                target_label: target.label().to_owned(),
                                config_path,
                                backup_path,
                                added: Vec::new(),
                                overwritten: Vec::new(),
                                renamed: Vec::new(),
                                skipped: sanitized_servers.iter().map(|s| s.name.clone()).collect(),
                                warning: Some(err),
                            });
                            continue;
                        }
                    }
                } else {
                    let mut fresh = serde_json::Map::new();
                    if target == ImportTargetKind::Waylode {
                        fresh.insert(
                            "version".to_owned(),
                            Value::Number(serde_json::Number::from(
                                crate::tool_config::CONFIG_VERSION,
                            )),
                        );
                    }
                    fresh
                };

                let servers = match root.get_mut("mcpServers") {
                    Some(Value::Object(map)) => map,
                    Some(_) => {
                        let err = format!("{} has a non-object `mcpServers` field", path.display());
                        result.warnings.push(err.clone());
                        result.targets.push(TargetApplyResult {
                            target,
                            target_label: target.label().to_owned(),
                            config_path,
                            backup_path,
                            added: Vec::new(),
                            overwritten: Vec::new(),
                            renamed: Vec::new(),
                            skipped: sanitized_servers.iter().map(|s| s.name.clone()).collect(),
                            warning: Some(err),
                        });
                        continue;
                    }
                    None => {
                        root.insert(
                            "mcpServers".to_owned(),
                            Value::Object(serde_json::Map::new()),
                        );
                        root.get_mut("mcpServers")
                            .and_then(Value::as_object_mut)
                            .expect("inserted mcpServers object")
                    }
                };

                for (name, entry) in &writes {
                    servers.insert(name.clone(), mcp_entry_to_json_value(entry));
                }

                match serde_json::to_string_pretty(&Value::Object(root)) {
                    Ok(mut text) => {
                        text.push('\n');
                        write_text_atomic(&path, &text)
                    }
                    Err(e) => Err(format!("could not serialize {}: {e}", path.display())),
                }
            }
        };

        match write_res {
            Ok(()) => {
                result.targets.push(TargetApplyResult {
                    target,
                    target_label: target.label().to_owned(),
                    config_path,
                    backup_path,
                    added,
                    overwritten,
                    renamed,
                    skipped,
                    warning: None,
                });
            }
            Err(err) => {
                result.warnings.push(err.clone());
                result.targets.push(TargetApplyResult {
                    target,
                    target_label: target.label().to_owned(),
                    config_path,
                    backup_path,
                    added: Vec::new(),
                    overwritten: Vec::new(),
                    renamed: Vec::new(),
                    skipped: sanitized_servers.iter().map(|s| s.name.clone()).collect(),
                    warning: Some(err),
                });
            }
        }
    }

    Ok(result)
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
    fn discovers_conductor_global_and_local_configs_without_mutating() {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let repo_a = workspace.path().join("repo-alpha");
        let repo_b = workspace.path().join("repo-beta");
        std::fs::create_dir_all(&repo_a).unwrap();
        std::fs::create_dir_all(&repo_b).unwrap();

        let quoted = |p: &Path| serde_json::to_string(&p.to_string_lossy()).unwrap();

        // Global ~/.conductor/settings.toml
        std::fs::create_dir_all(home.path().join(".conductor")).unwrap();
        let global_toml = format!(
            "[workspaces.core]\nrepositories = [{}]\n\n[mcp_servers.conductor_global]\ncommand = \"conductor-mcp\"\nargs = [\"--token\", \"sk-proj-secret1234567890abcdef\"]\n",
            quoted(&repo_a)
        );
        std::fs::write(home.path().join(".conductor/settings.toml"), &global_toml).unwrap();

        // Repo-local .conductor/settings.toml, .conductor/settings.local.toml, and conductor.json
        std::fs::create_dir_all(repo_a.join(".conductor")).unwrap();
        std::fs::write(
            repo_a.join(".conductor/settings.toml"),
            "[mcp_servers.local_shared]\ncommand = \"npx\"\nargs = [\"-y\", \"shared-mcp\"]\n",
        )
        .unwrap();
        std::fs::write(
            repo_a.join(".conductor/settings.local.toml"),
            "[mcp_servers.local_override]\ncommand = \"node\"\nargs = [\"override.js\"]\n",
        )
        .unwrap();
        let conductor_json = format!(
            r#"{{
                "workspace": "CoreTeam",
                "repositories": [{}],
                "mcpServers": {{
                    "conductor_json_srv": {{ "command": "uvx", "args": ["mcp-server"] }}
                }}
            }}"#,
            quoted(&repo_b)
        );
        std::fs::write(repo_a.join("conductor.json"), &conductor_json).unwrap();

        let preview = preview_workspace_imports_with_roots(
            Some(home.path()),
            None,
            ImportSourceFilter::Conductor,
            None,
        )
        .unwrap();

        assert!(preview.warnings.is_empty(), "{:?}", preview.warnings);
        assert!(
            preview
                .repositories
                .iter()
                .any(|r| r.source == "conductor" && r.group.as_deref() == Some("core")),
            "{:?}",
            preview.repositories
        );
        assert!(
            preview
                .repositories
                .iter()
                .any(|r| r.source == "conductor" && r.group.as_deref() == Some("CoreTeam")),
            "{:?}",
            preview.repositories
        );
        for expected in [
            "conductor_global",
            "local_shared",
            "local_override",
            "conductor_json_srv",
        ] {
            assert!(
                preview
                    .mcp_servers
                    .iter()
                    .any(|m| m.source == "conductor" && m.name == expected),
                "missing {expected} in {:?}",
                preview.mcp_servers
            );
        }
        let global_srv = preview
            .mcp_servers
            .iter()
            .find(|m| m.name == "conductor_global")
            .unwrap();
        assert!(
            !global_srv
                .args
                .join(" ")
                .contains("sk-proj-secret1234567890abcdef"),
            "secret must be redacted: {:?}",
            global_srv.args
        );
    }

    #[test]
    fn plan_detects_add_skip_conflict_and_symlink_without_writing() {
        let home = tempfile::tempdir().unwrap();
        let tools_dir = tempfile::tempdir().unwrap();
        let tools_json = tools_dir.path().join("tools.json");

        // Existing ~/.claude.json with `github` (different cmd -> conflict) and `devmap` (same -> skip)
        let claude_path = home.path().join(".claude.json");
        let claude_orig = r#"{
  "theme": "dark",
  "mcpServers": {
    "github": { "command": "old-github-mcp", "args": [] },
    "devmap": { "command": "devmap", "args": ["mcp"] }
  }
}
"#;
        std::fs::write(&claude_path, claude_orig).unwrap();

        // Symlinked ~/.cursor/mcp.json must be blocked and warned
        #[cfg(unix)]
        {
            std::fs::create_dir_all(home.path().join(".cursor")).unwrap();
            let real_target = home.path().join("elsewhere.json");
            std::fs::write(&real_target, "{}").unwrap();
            std::os::unix::fs::symlink(&real_target, home.path().join(".cursor/mcp.json")).unwrap();
        }

        let req = WorkspaceImportPlanRequest {
            mcp_servers: vec![
                ImportedMcpEntry {
                    name: "github".to_owned(),
                    command: "npx".to_owned(),
                    args: vec![
                        "-y".to_owned(),
                        "@modelcontextprotocol/server-github".to_owned(),
                    ],
                    source: "cursor".to_owned(),
                },
                ImportedMcpEntry {
                    name: "devmap".to_owned(),
                    command: "devmap".to_owned(),
                    args: vec!["mcp".to_owned()],
                    source: "claude_code".to_owned(),
                },
                ImportedMcpEntry {
                    name: "linear".to_owned(),
                    command: "npx".to_owned(),
                    args: vec!["linear-mcp".to_owned()],
                    source: "conductor".to_owned(),
                },
            ],
            targets: vec![
                ImportTargetKind::Waylode,
                ImportTargetKind::ClaudeCode,
                ImportTargetKind::Codex,
                ImportTargetKind::Cursor,
            ],
        };

        let plan =
            plan_workspace_import_with_roots(Some(home.path()), Some(&tools_json), &req).unwrap();

        let claude_plan = plan
            .targets
            .iter()
            .find(|t| t.target == ImportTargetKind::ClaudeCode)
            .unwrap();
        assert!(!claude_plan.blocked);
        assert_eq!(claude_plan.items[0].action, PlannedServerAction::Conflict);
        assert_eq!(
            claude_plan.items[0].suggested_rename.as_deref(),
            Some("github-cursor")
        );
        assert_eq!(claude_plan.items[1].action, PlannedServerAction::Skip);
        assert_eq!(claude_plan.items[2].action, PlannedServerAction::Add);

        #[cfg(unix)]
        {
            let cursor_plan = plan
                .targets
                .iter()
                .find(|t| t.target == ImportTargetKind::Cursor)
                .unwrap();
            assert!(cursor_plan.blocked);
            assert!(cursor_plan
                .warning
                .as_deref()
                .unwrap_or_default()
                .contains("symlink"));
        }

        // Dry-run plan must never create or modify any file.
        assert!(!tools_json.exists());
        assert!(!home.path().join(".codex/config.toml").exists());
        assert_eq!(std::fs::read_to_string(&claude_path).unwrap(), claude_orig);
    }

    #[test]
    fn apply_resolves_conflicts_creates_backups_and_preserves_json_and_toml_keys() {
        let home = tempfile::tempdir().unwrap();
        let tools_dir = tempfile::tempdir().unwrap();
        let tools_json = tools_dir.path().join("tools.json");

        // Pre-populate ~/.claude.json with unrelated keys + conflicting `github`
        let claude_path = home.path().join(".claude.json");
        std::fs::write(
            &claude_path,
            r#"{
  "numStartups": 42,
  "mcpServers": {
    "github": { "command": "old-github", "args": [] }
  }
}
"#,
        )
        .unwrap();

        // Pre-populate ~/.codex/config.toml with comments, unrelated settings, and conflicting `github`
        std::fs::create_dir_all(home.path().join(".codex")).unwrap();
        let codex_path = home.path().join(".codex/config.toml");
        std::fs::write(
            &codex_path,
            "# Codex user config\nmodel = \"o3\"\n\n[mcp_servers.github]\ncommand = \"old-codex-github\"\nargs = [\"--legacy\"]\n\n[projects.\"/tmp/demo\"]\ntrust_level = \"trusted\"\n",
        )
        .unwrap();

        let apply_req = WorkspaceImportApplyRequest {
            mcp_servers: vec![
                ImportedMcpEntry {
                    name: "github".to_owned(),
                    command: "npx".to_owned(),
                    args: vec!["-y".to_owned(), "github-mcp".to_owned()],
                    source: "cursor".to_owned(),
                },
                ImportedMcpEntry {
                    name: "linear".to_owned(),
                    command: "npx".to_owned(),
                    args: vec!["linear-mcp".to_owned()],
                    source: "conductor".to_owned(),
                },
            ],
            targets: vec![
                ImportTargetKind::Waylode,
                ImportTargetKind::ClaudeCode,
                ImportTargetKind::Codex,
            ],
            resolutions: vec![
                McpConflictChoice {
                    target: ImportTargetKind::ClaudeCode,
                    server_name: "github".to_owned(),
                    source: "cursor".to_owned(),
                    resolution: ConflictResolution::Rename,
                    rename_to: Some("github-cursor".to_owned()),
                },
                McpConflictChoice {
                    target: ImportTargetKind::Codex,
                    server_name: "github".to_owned(),
                    source: "cursor".to_owned(),
                    resolution: ConflictResolution::Overwrite,
                    rename_to: None,
                },
            ],
        };

        let res =
            apply_workspace_import_with_roots(Some(home.path()), Some(&tools_json), &apply_req)
                .unwrap();
        assert!(res.warnings.is_empty(), "{:?}", res.warnings);

        // 1. Waylode tools.json created with version=1 and both servers
        let tools_val: Value =
            serde_json::from_str(&std::fs::read_to_string(&tools_json).unwrap()).unwrap();
        assert_eq!(tools_val["version"], 1);
        assert_eq!(tools_val["mcpServers"]["github"]["command"], "npx");
        assert_eq!(tools_val["mcpServers"]["linear"]["command"], "npx");

        // 2. Claude Code preserved unrelated `numStartups`, kept `github`, renamed incoming to `github-cursor`, added `linear`, and created backup
        let claude_res = res
            .targets
            .iter()
            .find(|t| t.target == ImportTargetKind::ClaudeCode)
            .unwrap();
        assert!(claude_res.backup_path.is_some());
        assert!(Path::new(claude_res.backup_path.as_deref().unwrap()).is_file());
        assert_eq!(claude_res.renamed, vec!["github-cursor"]);
        assert_eq!(claude_res.added, vec!["linear"]);
        let claude_val: Value =
            serde_json::from_str(&std::fs::read_to_string(&claude_path).unwrap()).unwrap();
        assert_eq!(claude_val["numStartups"], 42);
        assert_eq!(claude_val["mcpServers"]["github"]["command"], "old-github");
        assert_eq!(claude_val["mcpServers"]["github-cursor"]["command"], "npx");
        assert_eq!(claude_val["mcpServers"]["linear"]["command"], "npx");

        // 3. Codex preserved comments, `model = "o3"`, and `[projects."/tmp/demo"]`, overwrote `github`, added `linear`, and created backup
        let codex_res = res
            .targets
            .iter()
            .find(|t| t.target == ImportTargetKind::Codex)
            .unwrap();
        assert!(codex_res.backup_path.is_some());
        assert!(Path::new(codex_res.backup_path.as_deref().unwrap()).is_file());
        assert_eq!(codex_res.overwritten, vec!["github"]);
        assert_eq!(codex_res.added, vec!["linear"]);
        let codex_text = std::fs::read_to_string(&codex_path).unwrap();
        assert!(codex_text.contains("# Codex user config"));
        assert!(codex_text.contains("model = \"o3\""));
        assert!(codex_text.contains("[projects.\"/tmp/demo\"]"));
        let (_repos, parsed_mcps) = parse_codex_toml(&codex_text);
        let gh = parsed_mcps.iter().find(|m| m.name == "github").unwrap();
        assert_eq!(gh.command, "npx");
        assert_eq!(gh.args, vec!["-y", "github-mcp"]);
        assert!(parsed_mcps.iter().any(|m| m.name == "linear"));
    }
}
