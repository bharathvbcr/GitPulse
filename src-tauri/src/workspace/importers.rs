// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Read-only, non-destructive importers for migrating repositories, workspace
//! groups, and MCP server entries from VS Code / Cursor (`.code-workspace`
//! JSONC + `~/.cursor/mcp.json`), GitKraken recent profiles, GitHub Desktop
//! (its IndexedDB repository list), Sublime Merge (its session file), Claude
//! Code (`~/.claude.json`), and Codex (`~/.codex/config.toml`).
//!
//! Never mutates any external configuration file.

use super::chromium_idb;
use crate::ipc_error::{CommandError, IpcError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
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
    /// The file that defines the group. Two files can use one name.
    pub group_id: Option<String>,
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
    GitHubDesktop,
    SublimeMerge,
    ClaudeCode,
    Codex,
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
            "github_desktop" | "githubdesktop" => Ok(Self::GitHubDesktop),
            "sublime_merge" | "sublimemerge" => Ok(Self::SublimeMerge),
            "claude" | "claude_code" | "claudecode" => Ok(Self::ClaudeCode),
            "codex" => Ok(Self::Codex),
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

    if filter.includes(ImportSourceFilter::GitHubDesktop) {
        let mut roots = vec![
            home.join("Library/Application Support"),
            home.join(".config"),
        ];
        roots.extend(appdata.map(Path::to_path_buf));
        for root in roots {
            scan_github_desktop(&root.join("GitHub Desktop"), &mut acc);
        }
    }

    if filter.includes(ImportSourceFilter::SublimeMerge) {
        let mut roots = vec![
            home.join("Library/Application Support/Sublime Merge"),
            home.join(".config/sublime-merge"),
        ];
        roots.extend(appdata.map(|appdata| appdata.join("Sublime Merge")));
        for root in roots {
            scan_sublime_merge(&root, &mut acc);
        }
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

    Ok(acc.finish())
}

#[derive(Default)]
struct Accumulator {
    scanned_sources: BTreeSet<String>,
    /// Rows already listed for one `(source, path)`: one per group.
    seen_repos: BTreeMap<(String, String), Vec<usize>>,
    repositories: Vec<ImportedRepoEntry>,
    seen_mcps: BTreeSet<(String, String, String)>,
    mcp_servers: Vec<ImportedMcpEntry>,
    warnings: Vec<String>,
}

impl Accumulator {
    fn record_source(&mut self, path: &Path) {
        self.scanned_sources.insert(path.display().to_string());
    }

    fn push_repo(
        &mut self,
        raw_path: &str,
        name: Option<&str>,
        source: &str,
        group: Option<(&str, &Path)>,
    ) {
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
        group: Option<(&str, &Path)>,
    ) {
        let path_str = path.to_string_lossy().into_owned();
        if path_str.trim().is_empty() {
            return;
        }
        let (group, group_id) = group
            .map(|(name, file)| (name.trim(), file))
            .filter(|(name, _)| !name.is_empty())
            .map(|(name, file)| (name.to_owned(), file.to_string_lossy().into_owned()))
            .unzip();
        // An editor lists a folder on its own and again inside each workspace
        // that holds it. Each group is kept, and a row without one gives way.
        let rows = self
            .seen_repos
            .entry((source.to_owned(), path_str.clone()))
            .or_default();
        if let Some(&first) = rows.first() {
            if group.is_none() {
                return;
            }
            if self.repositories[first].group.is_none() {
                self.repositories[first].group = group;
                self.repositories[first].group_id = group_id;
                return;
            }
            if rows
                .iter()
                .any(|&row| self.repositories[row].group_id == group_id)
            {
                return;
            }
        }
        rows.push(self.repositories.len());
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
            group,
            group_id,
        });
    }

    fn push_mcp(&mut self, name: &str, command: &str, args: Vec<String>, source: &str) {
        let name = name.trim();
        let command = crate::ledger::redact::full_text(command.trim());
        if name.is_empty() || command.is_empty() {
            return;
        }
        let clean_args: Vec<String> = args
            .into_iter()
            .map(|a| crate::ledger::redact::full_text(&a))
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
                .then_with(|| a.group_id.cmp(&b.group_id))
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
    String::from_utf8(read_bounded_bytes(path)?)
        .map_err(|e| format!("read {}: {e}", path.display()))
}

fn read_bounded_bytes(path: &Path) -> Result<Vec<u8>, String> {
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
    let mut bytes = Vec::new();
    file.take(MAX_IMPORT_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    if bytes.len() as u64 > MAX_IMPORT_FILE_BYTES {
        return Err(format!(
            "{} exceeds {} bytes import cap",
            path.display(),
            MAX_IMPORT_FILE_BYTES
        ));
    }
    Ok(bytes)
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
        scan_github_desktop(path, acc);
        scan_sublime_merge(path, acc);
        let cursor_mcp = path.join(".cursor/mcp.json");
        if cursor_mcp.is_file() {
            scan_mcp_json_file(&cursor_mcp, "cursor", acc);
        }
        let dot_mcp = path.join(".mcp.json");
        if dot_mcp.is_file() {
            scan_mcp_json_file(&dot_mcp, "claude_code", acc);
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
    } else if name == SUBLIME_SESSION {
        scan_sublime_session(path, acc);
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
        scan_gitkraken_config(path, acc);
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
                    repo.group.as_deref().map(|name| (name, path)),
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
            group_id: group
                .is_some()
                .then(|| workspace_file.to_string_lossy().into_owned()),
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
            scan_gitkraken_config(&root_cfg, acc);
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
                        scan_gitkraken_config(&cfg, acc);
                    }
                }
            }
        }
    }
}

fn scan_gitkraken_config(path: &Path, acc: &mut Accumulator) {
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
    // Only a name the person gave the profile makes a group. Its folder name is
    // an identifier.
    let profile_name = val
        .get("profileName")
        .or_else(|| val.get("name"))
        .and_then(Value::as_str)
        .map(|name| (name, path));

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

/// Reads the repositories GitHub Desktop lists. They are in its page's
/// IndexedDB: the `repositories` table of `Database`, whose fields are in
/// `app/src/lib/databases/repositories-database.ts` in desktop/desktop.
fn scan_github_desktop(app_data: &Path, acc: &mut Accumulator) {
    let pages = app_data.join("IndexedDB");
    let list = pages.join("file__0.indexeddb.leveldb");
    if !list.is_dir() {
        return;
    }
    acc.record_source(&list);
    let found = match chromium_idb::read_store(&list, "Database", "repositories") {
        Ok(found) => found,
        Err(error) => {
            acc.warnings.push(format!(
                "Could not read GitHub Desktop's repository list. Quit GitHub Desktop, then preview again. ({error})"
            ));
            return;
        }
    };
    let mut unreadable = found.unreadable;
    for repository in &found.rows {
        match github_desktop_path(repository) {
            Some(path) => {
                let alias = repository.get("alias").map(String::as_str);
                acc.push_repo(path, alias, "github_desktop", None);
            }
            None => unreadable += 1,
        }
    }
    if unreadable > 0 {
        acc.warnings.push(format!(
            "GitHub Desktop entries that could not be read: {unreadable}"
        ));
    }
}

/// Switching to a linked worktree replaces `path` and keeps the main folder,
/// which is what is left once the worktree is deleted.
fn github_desktop_path(repository: &std::collections::BTreeMap<String, String>) -> Option<&str> {
    let path = repository.get("path")?;
    let main = repository
        .get("mainWorktreePath")
        .filter(|main| !Path::new(path).is_dir() && Path::new(main).is_dir());
    Some(main.unwrap_or(path))
}

const SUBLIME_SESSION: &str = "Session.sublime_session";

fn scan_sublime_merge(data: &Path, acc: &mut Accumulator) {
    let session = data.join("Local").join(SUBLIME_SESSION);
    if session.is_file() {
        scan_sublime_session(&session, acc);
    }
}

/// Reads the repositories in Sublime Merge's session: the recent ones, newest
/// first, then any that are only open in a window. It writes the file when it
/// quits. The file also holds commit messages and searches, so nothing else in
/// it is read, and a parse error names only a place in it.
fn scan_sublime_session(path: &Path, acc: &mut Accumulator) {
    #[derive(Default, serde::Deserialize)]
    #[serde(default)]
    struct Session {
        recent: Vec<Repository>,
        windows: Vec<Window>,
    }
    #[derive(Default, serde::Deserialize)]
    #[serde(default)]
    struct Window {
        tabs: Vec<Repository>,
    }
    #[derive(Default, serde::Deserialize)]
    #[serde(default)]
    struct Repository {
        path: Option<String>,
    }

    acc.record_source(path);
    // A folder's name can be any bytes on Linux, and is stored as it is. One
    // that is not text must not hide the rest.
    let text = match read_bounded_bytes(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) => {
            acc.warnings.push(error);
            return;
        }
    };
    let session: Session = match serde_json::from_str(&text) {
        Ok(session) => session,
        Err(error) => {
            acc.warnings.push(format!(
                "Could not parse {}: line {}, column {}",
                path.display(),
                error.line(),
                error.column()
            ));
            return;
        }
    };
    let tabs = session.windows.into_iter().flat_map(|window| window.tabs);
    for repository in session.recent.into_iter().chain(tabs) {
        let Some(path) = repository.path else {
            continue;
        };
        let path = if cfg!(windows) {
            sublime_windows_path(path)
        } else {
            path
        };
        acc.push_repo(&path, None, "sublime_merge", None);
    }
}

/// Sublime's own files can write `C:\code` as `/C/code`.
fn sublime_windows_path(path: String) -> String {
    match path.as_bytes() {
        [b'/', drive, b'/', ..] if drive.is_ascii_alphabetic() => {
            format!("{}:{}", char::from(*drive), &path[2..]).replace('/', "\\")
        }
        _ => path,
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
                command: crate::ledger::redact::full_text(&command),
                args: spec
                    .args
                    .into_iter()
                    .map(|a| crate::ledger::redact::full_text(&a))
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
    fn github_desktop_repositories_are_found_and_damage_is_said() {
        let home = tempfile::tempdir().unwrap();
        // Joined a folder at a time, as the scan does: Windows keeps a `/` it is
        // given, and the paths are compared as text.
        let app_data = home.path().join(".config").join("GitHub Desktop");
        let list = app_data.join("IndexedDB").join("file__0.indexeddb.leveldb");
        super::chromium_idb::tests::unpack("unflushed", &list);
        let preview = |custom: Option<&Path>| {
            preview_workspace_imports_with_roots(
                Some(home.path()),
                None,
                ImportSourceFilter::parse(Some("github_desktop")).unwrap(),
                custom,
            )
            .unwrap()
        };

        let found = preview(None);
        assert!(found.warnings.is_empty(), "{:?}", found.warnings);
        assert_eq!(found.scanned_sources, [list.display().to_string()]);
        assert_eq!(found.repositories.len(), 6);
        let api = found.repositories.iter().find(|r| r.path == "/code/api");
        let api = api.expect("the first repository");
        assert_eq!(api.name, "API service", "the alias is its name");
        assert_eq!((api.source.as_str(), &api.group), ("github_desktop", &None));
        assert!(found.repositories.iter().any(|r| r.name == "café"));
        assert_eq!(preview(Some(&app_data)), found, "its folder can be named");

        std::fs::write(list.join("CURRENT"), "").unwrap();
        let damaged = preview(None);
        assert!(damaged.repositories.is_empty());
        assert_eq!(damaged.warnings.len(), 1);
        assert!(damaged.warnings[0].contains("Quit GitHub Desktop"));
    }

    /// The shape is what Sublime Merge build 2136 wrote on Linux.
    #[test]
    fn sublime_merge_repositories_are_found_and_nothing_private_is_shown() {
        let home = tempfile::tempdir().unwrap();
        let there = home.path().join("code/café 日本");
        std::fs::create_dir_all(&there).unwrap();
        let entry = |name: &str| home.path().join("code").join(name).display().to_string();
        let recent = |path: &str| {
            serde_json::json!({
                "path": path,
                "previous_commit_messages": ["a private message"],
                "search": { "history": ["a private search"] },
                "side_bar_visible": true,
            })
        };
        let session = serde_json::json!({
            "last_version": 2136,
            "project_dir": entry("not-a-repository"),
            "recent": [recent(&entry("café 日本")), recent(&entry("gone")), {}],
            "select_repository": { "last_filter": "", "selected_items": [] },
            "window_positions": { entry("closed-long-ago"): "0,0,0" },
            "windows": [
                { "tabs": [
                    { "path": entry("gone"), "selected": false },
                    { "path": entry("only-open"), "selected": true },
                    { "selected": false },
                ] },
                {},
            ],
        });
        let data = home.path().join(".config/sublime-merge");
        let file = data.join("Local").join(SUBLIME_SESSION);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let text = serde_json::to_string_pretty(&session).unwrap();
        std::fs::write(&file, &text).unwrap();
        let preview = |custom: Option<&Path>| {
            preview_workspace_imports_with_roots(
                Some(home.path()),
                None,
                ImportSourceFilter::parse(Some("sublime_merge")).unwrap(),
                custom,
            )
            .unwrap()
        };

        let found = preview(None);
        assert!(found.warnings.is_empty(), "{:?}", found.warnings);
        assert_eq!(found.scanned_sources, [file.display().to_string()]);
        let mut rows: Vec<_> = found
            .repositories
            .iter()
            .map(|row| (row.path.clone(), row.exists, row.source.as_str()))
            .collect();
        rows.sort();
        let mut expected = vec![
            (entry("café 日本"), true, "sublime_merge"),
            (entry("gone"), false, "sublime_merge"),
            (entry("only-open"), false, "sublime_merge"),
        ];
        expected.sort();
        assert_eq!(rows, expected);
        assert!(!serde_json::to_string(&found).unwrap().contains("private"));
        assert_eq!(preview(Some(&data)), found, "its folder can be named");
        assert_eq!(preview(Some(&file)), found, "and its file");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);

        // `caf\xe9` in place of `gone`, as a folder from an old disk can be.
        let mut bytes = text.clone().into_bytes();
        while let Some(at) = bytes.windows(4).position(|name| name == b"gone") {
            bytes[at..at + 4].copy_from_slice(b"caf\xe9");
        }
        std::fs::write(&file, bytes).unwrap();
        let paths: Vec<_> = preview(None)
            .repositories
            .into_iter()
            .map(|row| row.path)
            .collect();
        assert_eq!(paths.len(), 3);
        assert!(paths.contains(&entry("café 日本")) && paths.contains(&entry("only-open")));

        // An error that quoted the value would show it.
        std::fs::write(&file, r#"{ "recent": "a private message" }"#).unwrap();
        let damaged = preview(None);
        assert!(damaged.repositories.is_empty());
        assert_eq!(damaged.warnings.len(), 1);
        assert!(!damaged.warnings[0].contains("private"));
    }

    #[test]
    fn a_sublime_path_on_windows_gets_its_drive_back() {
        let path = |raw: &str| sublime_windows_path(raw.to_owned());
        assert_eq!(path("/C/code/my app"), r"C:\code\my app");
        assert_eq!(path("/d/"), r"d:\");
        for same in [
            r"C:\code",
            "C:/code",
            r"\\server\share",
            "//server/share",
            "/",
            "",
        ] {
            assert_eq!(path(same), same);
        }
    }

    #[test]
    fn a_deleted_worktree_gives_way_to_its_main_repository() {
        let home = tempfile::tempdir().unwrap();
        let main = home.path().join("main");
        let gone = home.path().join("gone");
        let row = |path: &Path| {
            std::collections::BTreeMap::from([
                ("path".to_owned(), path.display().to_string()),
                ("mainWorktreePath".to_owned(), main.display().to_string()),
            ])
        };
        assert_eq!(github_desktop_path(&row(&gone)), gone.to_str());
        std::fs::create_dir(&main).unwrap();
        assert_eq!(github_desktop_path(&row(&gone)), main.to_str());
        std::fs::create_dir(&gone).unwrap();
        assert_eq!(github_desktop_path(&row(&gone)), gone.to_str());
    }

    #[test]
    fn a_folder_keeps_every_group_that_lists_it() {
        let home = tempfile::tempdir().unwrap();
        let repo = home.path().join("api");
        std::fs::create_dir(&repo).unwrap();
        let mut entries =
            vec![serde_json::json!({ "folderUri": format!("file://{}", repo.display()) })];
        for name in ["backend", "everything", "backend"] {
            let ws = home.path().join(format!("{name}.code-workspace"));
            std::fs::write(&ws, r#"{ "folders": [{ "path": "api" }] }"#).unwrap();
            entries.push(serde_json::json!({
                "workspace": { "configPath": format!("file://{}", ws.display()) }
            }));
        }
        let storage = home.path().join(".config/Code/User/globalStorage");
        std::fs::create_dir_all(&storage).unwrap();
        std::fs::write(
            storage.join("storage.json"),
            serde_json::json!({ "openedPathsList": { "entries": entries } }).to_string(),
        )
        .unwrap();

        let preview = preview_workspace_imports_with_roots(
            Some(home.path()),
            None,
            ImportSourceFilter::Vscode,
            None,
        )
        .unwrap();
        let groups: Vec<_> = preview
            .repositories
            .iter()
            .map(|r| r.group.as_deref())
            .collect();
        assert_eq!(groups, [Some("backend"), Some("everything")]);
    }

    #[test]
    fn two_workspace_files_with_one_name_stay_two_groups() {
        let dir = tempfile::tempdir().unwrap();
        let mut acc = Accumulator::default();
        for owner in ["a", "b"] {
            let folder = dir.path().join(owner);
            std::fs::create_dir(&folder).unwrap();
            let ws = folder.join("project.code-workspace");
            std::fs::write(&ws, r#"{ "folders": [{ "path": "../shared" }] }"#).unwrap();
            scan_code_workspace_file(&ws, "vscode", &mut acc);
        }
        let found = acc.finish().repositories;
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found.iter().all(|r| r.group.as_deref() == Some("project")));
        assert_ne!(found[0].group_id, found[1].group_id);
    }

    #[test]
    fn a_gitkraken_profile_without_a_name_is_not_a_group() {
        let home = tempfile::tempdir().unwrap();
        let profile = home
            .path()
            .join(".gitkraken/profiles/d6e5a8ca26e14325a4275fc33b17e16f");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(
            profile.join("config"),
            r#"{ "recentRepos": ["/code/api"] }"#,
        )
        .unwrap();
        let preview = preview_workspace_imports_with_roots(
            Some(home.path()),
            None,
            ImportSourceFilter::GitKraken,
            None,
        )
        .unwrap();
        assert_eq!(preview.repositories.len(), 1);
        assert_eq!(preview.repositories[0].group, None);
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
    }
}
