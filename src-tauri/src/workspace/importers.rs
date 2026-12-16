//! Read-only, non-destructive importers for migrating repositories, workspace
//! groups, and MCP server entries from desktop Git clients (GitKraken, Fork,
//! Sublime Merge, lazygit, Tower, GitHub Desktop), VS Code / Cursor
//! (`.code-workspace` JSONC + `~/.cursor/mcp.json`), Claude Code
//! (`~/.claude.json`), and Codex (`~/.codex/config.toml`).
//!
//! External client scanners never mutate any external configuration file.
//! Direct MCP apply writes only to Waylode's own user `mcp.json` atomically
//! while refusing symlinks and redacting sensitive values.

use crate::ipc_error::{CommandError, IpcError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const MAX_IMPORT_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_MCP_APPLY_BATCH: usize = 64;
const MAX_MCP_NAME_LEN: usize = 128;
const MAX_MCP_COMMAND_LEN: usize = 1024;
const MAX_MCP_ARGS_COUNT: usize = 64;
const MAX_PLIST_DEPTH: usize = 64;
const MAX_PLIST_NODES: usize = 16_384;
const MAX_YAML_LIST_ITEMS: usize = 4_096;

/// `(raw_path, optional_display_name, optional_group)` parsed from an external
/// Git client configuration file.
pub type ParsedRepoTuple = (String, Option<String>, Option<String>);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceImportPreview {
    pub scanned_sources: Vec<String>,
    pub repositories: Vec<ImportedRepoEntry>,
    pub mcp_servers: Vec<ImportedMcpEntry>,
    #[serde(default)]
    pub gitkraken_profiles: Vec<GitKrakenProfileSummary>,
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

/// Redacted per-profile reference metadata extracted read-only from GitKraken
/// configurations (never synced into `~/.gitconfig` or `~/.ssh/config`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitKrakenProfileSummary {
    pub profile_name: String,
    pub source: String,
    pub git_user_name: Option<String>,
    pub git_user_email: Option<String>,
    pub ssh_key_path: Option<String>,
    pub use_local_ssh_agent: Option<bool>,
    pub workspace_names: Vec<String>,
}

/// Per-server outcome reported by [`cmd_workspace_import_apply_mcp`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedMcpServerOutcome {
    pub original_name: String,
    pub saved_name: String,
    pub source: String,
    pub status: String,
}

/// Summary returned after atomically applying discovered MCP servers into
/// Waylode's user `mcp.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyMcpServersResult {
    pub config_path: String,
    pub applied_count: usize,
    pub skipped_count: usize,
    pub renamed_count: usize,
    pub outcomes: Vec<AppliedMcpServerOutcome>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportSourceFilter {
    All,
    Vscode,
    Cursor,
    GitKraken,
    Fork,
    SublimeMerge,
    Lazygit,
    Tower,
    GitHubDesktop,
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
            "fork" => Ok(Self::Fork),
            "sublime_merge" | "sublimemerge" | "smerge" | "sublime" => Ok(Self::SublimeMerge),
            "lazygit" | "lazy_git" => Ok(Self::Lazygit),
            "tower" => Ok(Self::Tower),
            "github_desktop" | "githubdesktop" | "github" => Ok(Self::GitHubDesktop),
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

/// Explicitly validates, deduplicates, redacts, and atomically applies selected
/// discovered MCP server definitions into Waylode user configuration.
#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_workspace_import_apply_mcp(
    servers: Vec<ImportedMcpEntry>,
) -> Result<ApplyMcpServersResult, IpcError> {
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_workspace_import_apply_mcp"), move || {
            apply_imported_mcp_servers(servers)
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("workspace MCP apply task failed: {e}")))?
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
    let local_appdata = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    preview_workspace_imports_with_platform_roots(
        home.as_deref(),
        appdata.as_deref(),
        local_appdata.as_deref(),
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
    preview_workspace_imports_with_platform_roots(home, appdata, None, filter, custom_path)
}

pub fn preview_workspace_imports_with_platform_roots(
    home: Option<&Path>,
    appdata: Option<&Path>,
    local_appdata: Option<&Path>,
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
        if path_exists_or_symlink(&cursor_mcp) {
            scan_mcp_json_file(&cursor_mcp, "cursor", &mut acc);
        }
    }

    if filter.includes(ImportSourceFilter::GitKraken) {
        scan_gitkraken(home, appdata, &mut acc);
    }

    if filter.includes(ImportSourceFilter::Fork) {
        scan_fork(home, appdata, local_appdata, &mut acc);
    }

    if filter.includes(ImportSourceFilter::SublimeMerge) {
        scan_sublime_merge(home, appdata, &mut acc);
    }

    if filter.includes(ImportSourceFilter::Lazygit) {
        scan_lazygit(home, appdata, local_appdata, &mut acc);
    }

    if filter.includes(ImportSourceFilter::Tower) {
        scan_tower(home, appdata, local_appdata, &mut acc);
    }

    if filter.includes(ImportSourceFilter::GitHubDesktop) {
        scan_github_desktop(home, appdata, &mut acc);
    }

    if filter.includes(ImportSourceFilter::ClaudeCode) {
        let claude_json = home.join(".claude.json");
        if path_exists_or_symlink(&claude_json) {
            scan_claude_json(&claude_json, &mut acc);
        }
        let claude_mcp = home.join(".claude/mcp.json");
        if path_exists_or_symlink(&claude_mcp) {
            scan_mcp_json_file(&claude_mcp, "claude_code", &mut acc);
        }
    }

    if filter.includes(ImportSourceFilter::Codex) {
        let codex_toml = home.join(".codex/config.toml");
        if path_exists_or_symlink(&codex_toml) {
            scan_codex_toml(&codex_toml, &mut acc);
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
    gitkraken_profiles: BTreeMap<String, GitKrakenProfileSummary>,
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
        let command = crate::ledger::redact::text(command.trim());
        if name.is_empty() || command.is_empty() {
            return;
        }
        let clean_args: Vec<String> = args
            .into_iter()
            .map(|a| crate::ledger::redact::text(&a))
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

    fn record_gitkraken_profile(&mut self, summary: GitKrakenProfileSummary) {
        let key = format!("{}:{}", summary.source, summary.profile_name);
        match self.gitkraken_profiles.get_mut(&key) {
            Some(existing) => {
                if existing.git_user_name.is_none() {
                    existing.git_user_name = summary.git_user_name;
                }
                if existing.git_user_email.is_none() {
                    existing.git_user_email = summary.git_user_email;
                }
                if existing.ssh_key_path.is_none() {
                    existing.ssh_key_path = summary.ssh_key_path;
                }
                if existing.use_local_ssh_agent.is_none() {
                    existing.use_local_ssh_agent = summary.use_local_ssh_agent;
                }
                for ws in summary.workspace_names {
                    if !existing.workspace_names.contains(&ws) {
                        existing.workspace_names.push(ws);
                    }
                }
                existing.workspace_names.sort();
            }
            None => {
                let mut summary = summary;
                summary.workspace_names.sort();
                summary.workspace_names.dedup();
                self.gitkraken_profiles.insert(key, summary);
            }
        }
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
            gitkraken_profiles: self.gitkraken_profiles.into_values().collect(),
            warnings: self.warnings,
        }
    }
}

fn path_exists_or_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn dedup_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for p in paths {
        if seen.insert(p.clone()) {
            out.push(p);
        }
    }
    out
}

fn read_bounded_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let meta =
        std::fs::symlink_metadata(path).map_err(|e| format!("inspect {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "Refusing to read symlinked config file {} (select a regular file via custom path if intended)",
            path.display()
        ));
    }
    if !meta.is_file() {
        return Err(format!(
            "Refusing to read non-regular config file {}",
            path.display()
        ));
    }
    if meta.len() > MAX_IMPORT_FILE_BYTES {
        return Err(format!(
            "{} exceeds {} bytes import cap",
            path.display(),
            MAX_IMPORT_FILE_BYTES
        ));
    }
    let file = std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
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

fn read_bounded(path: &Path) -> Result<String, String> {
    let bytes = read_bounded_bytes(path)?;
    if bytes.starts_with(b"bplist") {
        return Err(format!(
            "{} uses an unsupported binary plist format; convert to XML (`plutil -convert xml1`) or choose a custom path",
            path.display()
        ));
    }
    if bytes.contains(&0) {
        return Err(format!(
            "{} uses an unsupported binary format; select a custom exported config file instead",
            path.display()
        ));
    }
    String::from_utf8(bytes).map_err(|_| {
        format!(
            "{} is not valid UTF-8 (unsupported binary format); select a custom exported config file instead",
            path.display()
        )
    })
}

fn scan_custom_path(path: &Path, acc: &mut Accumulator) {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(_) => {
            acc.warnings.push(format!(
                "Custom import path does not exist: {}",
                path.display()
            ));
            return;
        }
    };
    if meta.file_type().is_symlink() {
        acc.warnings.push(format!(
            "Refusing to read symlinked config path: {}",
            path.display()
        ));
        return;
    }
    if meta.is_dir() {
        let cursor_mcp = path.join(".cursor/mcp.json");
        if path_exists_or_symlink(&cursor_mcp) {
            scan_mcp_json_file(&cursor_mcp, "cursor", acc);
        }
        let dot_mcp = path.join(".mcp.json");
        if path_exists_or_symlink(&dot_mcp) {
            scan_mcp_json_file(&dot_mcp, "claude_code", acc);
        }
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten().take(128) {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("code-workspace")
                    && path_exists_or_symlink(&p)
                {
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
    let lower_name = name.to_ascii_lowercase();
    let lower_path = path.to_string_lossy().to_ascii_lowercase();
    if lower_name.ends_with(".code-workspace") {
        scan_code_workspace_file(path, "code_workspace", acc);
    } else if lower_name == "config.toml" {
        scan_codex_toml(path, acc);
    } else if lower_name == ".claude.json" {
        scan_claude_json(path, acc);
    } else if lower_name.ends_with(".plist") {
        scan_tower_plist_file(path, acc);
    } else if lower_name == "state.yml" || lower_name == "state.yaml" {
        scan_lazygit_state_file(path, acc);
    } else if lower_name.ends_with(".sublime_session") {
        scan_sublime_merge_session_file(path, acc);
    } else if lower_name == "repositories.json" && lower_path.contains("fork") {
        scan_fork_repositories_file(path, acc);
    } else if lower_name == "repositories.json" && lower_path.contains("github") {
        scan_github_desktop_json_file(path, acc);
    } else if lower_name.ends_with(".json") {
        // Could be mcp.json, Fork repositories.json, GitHub Desktop JSON, or GitKraken config.
        if lower_name == "repositories.json" || lower_name == "local-repositories.json" {
            scan_fork_repositories_file(path, acc);
        } else {
            let source = if lower_path.contains("cursor") {
                "cursor"
            } else {
                "claude_code"
            };
            scan_mcp_json_file(path, source, acc);
        }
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
    for root in dedup_paths(roots) {
        let root_cfg = root.join("config");
        if path_exists_or_symlink(&root_cfg) {
            scan_gitkraken_config(&root_cfg, Some("default"), acc);
        }
        scan_gitkraken_workspace_dir(&root.join("workspaces"), Some("default"), acc);

        let profiles_dir = root.join("profiles");
        if profiles_dir.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&profiles_dir) {
                for entry in entries.flatten().take(64) {
                    let p = entry.path();
                    if !p.is_dir() {
                        continue;
                    }
                    let profile_group = p.file_name().and_then(|n| n.to_str()).map(str::to_owned);
                    let cfg = p.join("config");
                    if path_exists_or_symlink(&cfg) {
                        scan_gitkraken_config(&cfg, profile_group.as_deref(), acc);
                    }
                    scan_gitkraken_workspace_dir(
                        &p.join("workspaces"),
                        profile_group.as_deref(),
                        acc,
                    );
                }
            }
        }
    }
}

fn scan_gitkraken_workspace_dir(ws_dir: &Path, default_group: Option<&str>, acc: &mut Accumulator) {
    if !ws_dir.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(ws_dir) else {
        return;
    };
    for entry in entries.flatten().take(64) {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json")
            || !path_exists_or_symlink(&path)
        {
            continue;
        }
        acc.record_source(&path);
        let text = match read_bounded(&path) {
            Ok(t) => t,
            Err(e) => {
                acc.warnings.push(e);
                continue;
            }
        };
        let val: Value = match serde_json::from_str(&strip_jsonc(&text)) {
            Ok(v) => v,
            Err(e) => {
                acc.warnings
                    .push(format!("Could not parse {}: {e}", path.display()));
                continue;
            }
        };
        let fallback_name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty());
        let ws_name = val
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(fallback_name);
        let group_label = format_gitkraken_group(default_group, ws_name);
        extract_gitkraken_repo_list(&val, group_label.as_deref(), acc);
        if let Some(ws_label) = ws_name {
            acc.record_gitkraken_profile(GitKrakenProfileSummary {
                profile_name: default_group.unwrap_or("default").to_owned(),
                source: "gitkraken".to_owned(),
                git_user_name: None,
                git_user_email: None,
                ssh_key_path: None,
                use_local_ssh_agent: None,
                workspace_names: vec![ws_label.to_owned()],
            });
        }
    }
}

fn format_gitkraken_group(profile: Option<&str>, sub: Option<&str>) -> Option<String> {
    match (
        profile.map(str::trim).filter(|s| !s.is_empty()),
        sub.map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(p), Some(s)) if !p.eq_ignore_ascii_case(s) => Some(format!("{p} / {s}")),
        (_, Some(s)) => Some(s.to_owned()),
        (Some(p), None) => Some(p.to_owned()),
        (None, None) => None,
    }
}

fn extract_gitkraken_repo_items(items: &[Value], group: Option<&str>, acc: &mut Accumulator) {
    for item in items {
        match item {
            Value::String(s) => acc.push_repo(s, None, "gitkraken", group),
            Value::Object(obj) => {
                let raw = obj
                    .get("path")
                    .or_else(|| obj.get("repoPath"))
                    .or_else(|| obj.get("localPath"))
                    .or_else(|| obj.get("root"))
                    .and_then(Value::as_str);
                let name = obj.get("name").and_then(Value::as_str);
                if let Some(raw) = raw {
                    acc.push_repo(raw, name, "gitkraken", group);
                }
            }
            _ => {}
        }
    }
}

fn extract_gitkraken_repo_list(val: &Value, group: Option<&str>, acc: &mut Accumulator) {
    for key in [
        "repositories",
        "repos",
        "repoPaths",
        "localRepos",
        "projects",
    ] {
        if let Some(arr) = val.get(key).and_then(Value::as_array) {
            extract_gitkraken_repo_items(arr, group, acc);
        }
    }
}

fn redact_profile_field(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let redacted = crate::ledger::redact::text(trimmed);
    if redacted.trim().is_empty() {
        None
    } else {
        Some(redacted)
    }
}

fn redact_ssh_path_reference(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Never surface raw private key material if a config accidentally embeds it.
    if trimmed.contains("-----BEGIN") || trimmed.contains('\n') || trimmed.contains('\r') {
        return Some("<redacted-ssh-key>".to_owned());
    }
    redact_profile_field(Some(trimmed))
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
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(default_group);

    for key in ["recentRepos", "repositories", "projects", "recentProjects"] {
        if let Some(arr) = val.get(key).and_then(Value::as_array) {
            extract_gitkraken_repo_items(arr, profile_name, acc);
        }
    }

    // Bookmarked / pinned / favorite repositories.
    let bookmark_group = format_gitkraken_group(profile_name, Some("Bookmarks"));
    for key in [
        "bookmarks",
        "bookmarkedRepos",
        "pinnedRepos",
        "favorites",
        "favoriteRepos",
    ] {
        if let Some(arr) = val.get(key).and_then(Value::as_array) {
            extract_gitkraken_repo_items(arr, bookmark_group.as_deref(), acc);
        } else if let Some(obj) = val.get(key).and_then(Value::as_object) {
            for (folder_name, entry) in obj {
                let grp = format_gitkraken_group(profile_name, Some(folder_name));
                if let Some(arr) = entry.as_array() {
                    extract_gitkraken_repo_items(arr, grp.as_deref(), acc);
                } else if let Some(s) = entry.as_str() {
                    acc.push_repo(s, None, "gitkraken", grp.as_deref());
                } else if entry.is_object() {
                    extract_gitkraken_repo_items(std::slice::from_ref(entry), grp.as_deref(), acc);
                }
            }
        }
    }

    // Inline workspace definitions.
    let mut workspace_names = Vec::new();
    if let Some(workspaces) = val.get("workspaces") {
        match workspaces {
            Value::Array(arr) => {
                for ws in arr {
                    let ws_name = ws
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if let Some(name) = ws_name {
                        workspace_names.push(name.to_owned());
                    }
                    let grp = format_gitkraken_group(profile_name, ws_name);
                    extract_gitkraken_repo_list(ws, grp.as_deref(), acc);
                }
            }
            Value::Object(map) => {
                for (ws_key, ws) in map {
                    let ws_name = ws
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(ws_key.as_str());
                    if !ws_name.is_empty() {
                        workspace_names.push(ws_name.to_owned());
                    }
                    let grp = format_gitkraken_group(profile_name, Some(ws_name));
                    if let Some(arr) = ws.as_array() {
                        extract_gitkraken_repo_items(arr, grp.as_deref(), acc);
                    } else {
                        extract_gitkraken_repo_list(ws, grp.as_deref(), acc);
                    }
                }
            }
            _ => {}
        }
    }

    // Redacted per-profile Git author and SSH path reference metadata.
    let git_user_name = redact_profile_field(
        val.get("userName")
            .or_else(|| val.pointer("/git/user/name"))
            .or_else(|| val.pointer("/user/name"))
            .or_else(|| val.get("authorName"))
            .and_then(Value::as_str),
    );
    let git_user_email = redact_profile_field(
        val.get("userEmail")
            .or_else(|| val.pointer("/git/user/email"))
            .or_else(|| val.pointer("/user/email"))
            .or_else(|| val.get("authorEmail"))
            .and_then(Value::as_str),
    );
    let ssh_key_path = redact_ssh_path_reference(
        val.get("sshPrivateKey")
            .or_else(|| val.get("sshPublicKey"))
            .or_else(|| val.pointer("/ssh/privateKey"))
            .or_else(|| val.pointer("/ssh/publicKey"))
            .or_else(|| val.get("sshKeyPath"))
            .and_then(Value::as_str),
    );
    let use_local_ssh_agent = val
        .get("useLocalAgent")
        .or_else(|| val.pointer("/ssh/useLocalAgent"))
        .and_then(Value::as_bool);

    if git_user_name.is_some()
        || git_user_email.is_some()
        || ssh_key_path.is_some()
        || use_local_ssh_agent.is_some()
        || !workspace_names.is_empty()
    {
        acc.record_gitkraken_profile(GitKrakenProfileSummary {
            profile_name: profile_name.unwrap_or("default").to_owned(),
            source: "gitkraken".to_owned(),
            git_user_name,
            git_user_email,
            ssh_key_path,
            use_local_ssh_agent,
            workspace_names,
        });
    }
}

fn scan_fork(
    home: &Path,
    appdata: Option<&Path>,
    local_appdata: Option<&Path>,
    acc: &mut Accumulator,
) {
    let mut candidates = vec![
        home.join("Library/Application Support/com.DanPristupov.Fork/repositories.json"),
        home.join("Library/Application Support/Fork/repositories.json"),
        home.join(".config/Fork/repositories.json"),
        home.join("AppData/Local/Fork/repositories.json"),
    ];
    if let Some(ad) = appdata {
        candidates.push(ad.join("Fork/repositories.json"));
    }
    if let Some(lad) = local_appdata {
        candidates.push(lad.join("Fork/repositories.json"));
    }
    for path in dedup_paths(candidates) {
        if path_exists_or_symlink(&path) {
            scan_fork_repositories_file(&path, acc);
        }
    }
}

fn scan_fork_repositories_file(path: &Path, acc: &mut Accumulator) {
    acc.record_source(path);
    let text = match read_bounded(path) {
        Ok(t) => t,
        Err(e) => {
            acc.warnings.push(e);
            return;
        }
    };
    match parse_fork_repositories_json(&text) {
        Ok(repos) => {
            for (raw_path, name, group) in repos {
                acc.push_repo(&raw_path, name.as_deref(), "fork", group.as_deref());
            }
        }
        Err(err) => acc
            .warnings
            .push(format!("Could not parse {}: {err}", path.display())),
    }
}

/// Parses Fork `repositories.json` (flat `repositories`, `tabs`, or nested
/// `groups`) into `(path, optional_name, optional_group)` tuples.
pub fn parse_fork_repositories_json(text: &str) -> Result<Vec<ParsedRepoTuple>, String> {
    let val: Value =
        serde_json::from_str(&strip_jsonc(text)).map_err(|e| format!("invalid JSON: {e}"))?;
    let mut out = Vec::new();
    collect_fork_entries(&val, None, 0, &mut out);
    Ok(out)
}

fn collect_fork_entries(
    val: &Value,
    inherited_group: Option<&str>,
    depth: usize,
    out: &mut Vec<ParsedRepoTuple>,
) {
    if depth > 16 || out.len() >= MAX_YAML_LIST_ITEMS {
        return;
    }
    match val {
        Value::String(s) => {
            out.push((s.clone(), None, inherited_group.map(str::to_owned)));
        }
        Value::Array(arr) => {
            for item in arr {
                collect_fork_entries(item, inherited_group, depth + 1, out);
            }
        }
        Value::Object(obj) => {
            let local_group = obj
                .get("group")
                .or_else(|| obj.get("category"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or(inherited_group);

            if let Some(raw_path) = obj
                .get("path")
                .or_else(|| obj.get("repoPath"))
                .and_then(Value::as_str)
            {
                let name = obj
                    .get("name")
                    .or_else(|| obj.get("title"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                out.push((raw_path.to_owned(), name, local_group.map(str::to_owned)));
            }

            for key in ["repositories", "tabs", "recentRepositories"] {
                if let Some(sub) = obj.get(key) {
                    collect_fork_entries(sub, local_group, depth + 1, out);
                }
            }
            for group_key in ["groups", "folders", "children", "items"] {
                if let Some(arr) = obj.get(group_key).and_then(Value::as_array) {
                    for child in arr {
                        let child_group = child
                            .get("name")
                            .or_else(|| child.get("title"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        if child.get("path").is_some() || child.get("repoPath").is_some() {
                            collect_fork_entries(child, local_group, depth + 1, out);
                        } else {
                            let next_group = child_group.or(local_group);
                            collect_fork_entries(child, next_group, depth + 1, out);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn scan_sublime_merge(home: &Path, appdata: Option<&Path>, acc: &mut Accumulator) {
    let mut candidates = vec![
        home.join("Library/Application Support/Sublime Merge/Local/Session.sublime_session"),
        home.join(".config/sublime-merge/Local/Session.sublime_session"),
    ];
    if let Some(ad) = appdata {
        candidates.push(ad.join("Sublime Merge/Local/Session.sublime_session"));
    }
    for path in dedup_paths(candidates) {
        if path_exists_or_symlink(&path) {
            scan_sublime_merge_session_file(&path, acc);
        }
    }
}

fn scan_sublime_merge_session_file(path: &Path, acc: &mut Accumulator) {
    acc.record_source(path);
    let text = match read_bounded(path) {
        Ok(t) => t,
        Err(e) => {
            acc.warnings.push(e);
            return;
        }
    };
    match parse_sublime_merge_session(&text) {
        Ok(repos) => {
            for (raw_path, name, group) in repos {
                acc.push_repo(
                    &raw_path,
                    name.as_deref(),
                    "sublime_merge",
                    group.as_deref(),
                );
            }
        }
        Err(err) => acc
            .warnings
            .push(format!("Could not parse {}: {err}", path.display())),
    }
}

/// Parses Sublime Merge `Session.sublime_session` JSON into
/// `(path, optional_name, optional_group)` tuples.
pub fn parse_sublime_merge_session(text: &str) -> Result<Vec<ParsedRepoTuple>, String> {
    let val: Value =
        serde_json::from_str(&strip_jsonc(text)).map_err(|e| format!("invalid JSON: {e}"))?;
    let mut out = Vec::new();
    if let Some(recent) = val.get("recent").and_then(Value::as_array) {
        for item in recent {
            match item {
                Value::String(s) => out.push((s.clone(), None, Some("Recent".to_owned()))),
                Value::Object(obj) => {
                    if let Some(p) = obj.get("path").and_then(Value::as_str) {
                        let name = obj.get("name").and_then(Value::as_str).map(str::to_owned);
                        out.push((p.to_owned(), name, Some("Recent".to_owned())));
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(windows) = val.get("windows").and_then(Value::as_array) {
        for (idx, win) in windows.iter().enumerate() {
            let group = win
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Window {}", idx + 1));
            if let Some(tabs) = win.get("tabs").and_then(Value::as_array) {
                for tab in tabs {
                    let raw = tab
                        .get("path")
                        .or_else(|| tab.get("repo_path"))
                        .and_then(Value::as_str);
                    if let Some(raw) = raw {
                        let name = tab
                            .get("title")
                            .or_else(|| tab.get("name"))
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        out.push((raw.to_owned(), name, Some(group.clone())));
                    }
                }
            }
        }
    }
    Ok(out)
}

fn scan_lazygit(
    home: &Path,
    appdata: Option<&Path>,
    local_appdata: Option<&Path>,
    acc: &mut Accumulator,
) {
    let mut candidates = vec![
        home.join("Library/Application Support/lazygit/state.yml"),
        home.join(".config/lazygit/state.yml"),
        home.join(".local/state/lazygit/state.yml"),
        home.join("AppData/Local/lazygit/state.yml"),
    ];
    if let Some(ad) = appdata {
        candidates.push(ad.join("lazygit/state.yml"));
    }
    if let Some(lad) = local_appdata {
        candidates.push(lad.join("lazygit/state.yml"));
    }
    for path in dedup_paths(candidates) {
        if path_exists_or_symlink(&path) {
            scan_lazygit_state_file(&path, acc);
        }
    }
}

fn scan_lazygit_state_file(path: &Path, acc: &mut Accumulator) {
    acc.record_source(path);
    let text = match read_bounded(path) {
        Ok(t) => t,
        Err(e) => {
            acc.warnings.push(e);
            return;
        }
    };
    for repo in parse_lazygit_state_yaml(&text) {
        acc.push_repo(&repo, None, "lazygit", Some("Recent"));
    }
}

/// Parses `recentrepos` entries from a lazygit `state.yml` without adding a
/// YAML crate dependency.
pub fn parse_lazygit_state_yaml(text: &str) -> Vec<String> {
    let mut repos = Vec::new();
    let mut in_recent = false;
    let mut key_indent: usize = 0;

    for raw_line in text.lines() {
        let stripped = strip_toml_comment(raw_line);
        let trimmed_end = stripped.trim_end();
        let trimmed = trimmed_end.trim_start();
        if trimmed.is_empty() {
            continue;
        }
        let indent = trimmed_end.len() - trimmed.len();

        if !in_recent {
            if let Some(rest) = trimmed.strip_prefix("recentrepos:") {
                let rest = rest.trim();
                if rest.starts_with('[') && rest.ends_with(']') {
                    for item in parse_yaml_flow_list(rest) {
                        if repos.len() >= MAX_YAML_LIST_ITEMS {
                            break;
                        }
                        if !item.is_empty() {
                            repos.push(item);
                        }
                    }
                    break;
                }
                in_recent = true;
                key_indent = indent;
            }
            continue;
        }

        if let Some(item_raw) = trimmed.strip_prefix('-') {
            let is_seq_item = item_raw.is_empty()
                || item_raw
                    .chars()
                    .next()
                    .is_some_and(|c| c == ' ' || c == '\t');
            if is_seq_item && indent >= key_indent {
                let item = unquote_yaml_scalar(item_raw.trim());
                if !item.is_empty() {
                    repos.push(item);
                    if repos.len() >= MAX_YAML_LIST_ITEMS {
                        break;
                    }
                }
                continue;
            }
        }

        // Another top-level or sibling key ends the `recentrepos` sequence.
        if indent <= key_indent {
            break;
        }
    }

    repos
}

fn parse_yaml_flow_list(raw: &str) -> Vec<String> {
    let Some(inner) = raw.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in inner.chars() {
        match quote {
            Some(q) => {
                if escaped {
                    cur.push(ch);
                    escaped = false;
                } else if q == '"' && ch == '\\' {
                    cur.push(ch);
                    escaped = true;
                } else if ch == q {
                    cur.push(ch);
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            None => match ch {
                '"' | '\'' => {
                    quote = Some(ch);
                    cur.push(ch);
                }
                ',' => {
                    let val = unquote_yaml_scalar(cur.trim());
                    if !val.is_empty() {
                        items.push(val);
                    }
                    cur.clear();
                }
                _ => cur.push(ch),
            },
        }
    }
    let tail = unquote_yaml_scalar(cur.trim());
    if !tail.is_empty() {
        items.push(tail);
    }
    items
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let s = raw.trim();
    if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        serde_json::from_str::<String>(s).unwrap_or_else(|_| s[1..s.len() - 1].to_owned())
    } else if s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2 {
        s[1..s.len() - 1].replace("''", "'")
    } else {
        s.to_owned()
    }
}

fn scan_tower(
    home: &Path,
    appdata: Option<&Path>,
    local_appdata: Option<&Path>,
    acc: &mut Accumulator,
) {
    let mut candidates = vec![
        home.join("Library/Application Support/com.fournova.Tower3/bookmarks-v2.plist"),
        home.join("Library/Application Support/com.fournova.Tower3/bookmarks.plist"),
        home.join("Library/Application Support/com.fournova.Tower2/bookmarks-v2.plist"),
        home.join("Library/Application Support/com.fournova.Tower2/bookmarks.plist"),
        home.join(".config/Tower/bookmarks-v2.plist"),
        home.join(".config/Tower/bookmarks.plist"),
        home.join("AppData/Local/fournova/Tower/bookmarks-v2.plist"),
        home.join("AppData/Local/fournova/Tower/bookmarks.plist"),
    ];
    if let Some(ad) = appdata {
        candidates.push(ad.join("fournova/Tower/bookmarks-v2.plist"));
        candidates.push(ad.join("fournova/Tower/bookmarks.plist"));
    }
    if let Some(lad) = local_appdata {
        candidates.push(lad.join("fournova/Tower/bookmarks-v2.plist"));
        candidates.push(lad.join("fournova/Tower/bookmarks.plist"));
    }
    for path in dedup_paths(candidates) {
        if path_exists_or_symlink(&path) {
            scan_tower_plist_file(&path, acc);
        }
    }
}

fn scan_tower_plist_file(path: &Path, acc: &mut Accumulator) {
    acc.record_source(path);
    let text = match read_bounded(path) {
        Ok(t) => t,
        Err(e) => {
            acc.warnings.push(e);
            return;
        }
    };
    match parse_tower_bookmarks_plist(&text) {
        Ok(repos) => {
            for (raw_path, name, group) in repos {
                acc.push_repo(&raw_path, name.as_deref(), "tower", group.as_deref());
            }
        }
        Err(err) => acc.warnings.push(format!(
            "Could not parse {} ({err}); try exporting XML bookmarks or selecting a custom path",
            path.display()
        )),
    }
}

#[derive(Debug, Clone)]
enum PlistValue {
    Dict(Vec<(String, PlistValue)>),
    Array(Vec<PlistValue>),
    String(String),
    Other,
}

impl PlistValue {
    fn get_str(&self, key: &str) -> Option<&str> {
        let PlistValue::Dict(entries) = self else {
            return None;
        };
        entries.iter().find_map(|(k, v)| {
            if k == key {
                match v {
                    PlistValue::String(s) => Some(s.as_str()),
                    _ => None,
                }
            } else {
                None
            }
        })
    }

    fn get(&self, key: &str) -> Option<&PlistValue> {
        let PlistValue::Dict(entries) = self else {
            return None;
        };
        entries
            .iter()
            .find_map(|(k, v)| if k == key { Some(v) } else { None })
    }
}

struct XmlPlistParser<'a> {
    src: &'a str,
    pos: usize,
    nodes: usize,
}

impl<'a> XmlPlistParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            nodes: 0,
        }
    }

    fn remaining(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_ws_and_prolog(&mut self) {
        loop {
            let rem = self.remaining();
            let trimmed = rem.trim_start();
            self.pos += rem.len() - trimmed.len();
            let rem = self.remaining();
            if rem.starts_with("<!--") {
                if let Some(end) = rem.find("-->") {
                    self.pos += end + 3;
                    continue;
                }
                self.pos = self.src.len();
                break;
            }
            if rem.starts_with("<?") {
                if let Some(end) = rem.find("?>") {
                    self.pos += end + 2;
                    continue;
                }
                self.pos = self.src.len();
                break;
            }
            if rem.starts_with("<!DOCTYPE") {
                if let Some(end) = rem.find('>') {
                    self.pos += end + 1;
                    continue;
                }
                self.pos = self.src.len();
                break;
            }
            break;
        }
    }

    fn next_tag(&mut self) -> Result<Option<(String, bool, bool)>, String> {
        self.skip_ws_and_prolog();
        let rem = self.remaining();
        if rem.is_empty() {
            return Ok(None);
        }
        let Some(lt) = rem.find('<') else {
            return Ok(None);
        };
        self.pos += lt;
        let rem = self.remaining();
        let Some(gt) = rem.find('>') else {
            return Err("unterminated XML tag".to_owned());
        };
        let inside = rem[1..gt].trim();
        self.pos += gt + 1;
        if inside.is_empty() {
            return Err("empty XML tag".to_owned());
        }
        let is_closing = inside.starts_with('/');
        let is_self_closing = !is_closing && inside.ends_with('/');
        let core = inside.trim_start_matches('/').trim_end_matches('/').trim();
        let name = core
            .split(|c: char| c.is_ascii_whitespace())
            .next()
            .unwrap_or_default()
            .to_owned();
        Ok(Some((name, is_closing, is_self_closing)))
    }

    fn read_text_until_close(&mut self, tag: &str) -> Result<String, String> {
        let close_pat = format!("</{tag}>");
        let rem = self.remaining();
        let Some(idx) = rem.find(&close_pat) else {
            return Err(format!("missing closing </{tag}> tag"));
        };
        let raw = &rem[..idx];
        self.pos += idx + close_pat.len();
        Ok(unescape_xml_entities(raw))
    }

    fn parse_value(&mut self, depth: usize) -> Result<PlistValue, String> {
        if depth > MAX_PLIST_DEPTH {
            return Err("plist nesting depth exceeded".to_owned());
        }
        let Some((tag, is_closing, is_self_closing)) = self.next_tag()? else {
            return Err("unexpected end of plist".to_owned());
        };
        if is_closing {
            return Err(format!("unexpected closing </{tag}> tag"));
        }
        self.parse_tag_value(&tag, is_self_closing, depth)
    }

    fn parse_tag_value(
        &mut self,
        tag: &str,
        is_self_closing: bool,
        depth: usize,
    ) -> Result<PlistValue, String> {
        self.nodes += 1;
        if self.nodes > MAX_PLIST_NODES {
            return Err("plist node limit exceeded".to_owned());
        }
        match tag {
            "dict" => {
                if is_self_closing {
                    return Ok(PlistValue::Dict(Vec::new()));
                }
                let mut entries = Vec::new();
                loop {
                    let Some((next, closing, next_self)) = self.next_tag()? else {
                        return Err("unterminated <dict>".to_owned());
                    };
                    if closing && next == "dict" {
                        break;
                    }
                    if closing || next != "key" {
                        return Err(format!("expected <key> inside <dict>, got <{next}>"));
                    }
                    let key = if next_self {
                        String::new()
                    } else {
                        self.read_text_until_close("key")?
                    };
                    let val = self.parse_value(depth + 1)?;
                    entries.push((key, val));
                }
                Ok(PlistValue::Dict(entries))
            }
            "array" => {
                if is_self_closing {
                    return Ok(PlistValue::Array(Vec::new()));
                }
                let mut items = Vec::new();
                loop {
                    let Some((next, closing, next_self)) = self.next_tag()? else {
                        return Err("unterminated <array>".to_owned());
                    };
                    if closing && next == "array" {
                        break;
                    }
                    if closing {
                        return Err(format!("unexpected closing </{next}> in <array>"));
                    }
                    items.push(self.parse_tag_value(&next, next_self, depth + 1)?);
                }
                Ok(PlistValue::Array(items))
            }
            "string" => {
                if is_self_closing {
                    Ok(PlistValue::String(String::new()))
                } else {
                    Ok(PlistValue::String(self.read_text_until_close("string")?))
                }
            }
            "integer" => {
                if !is_self_closing {
                    let _ = self.read_text_until_close("integer")?;
                }
                Ok(PlistValue::Other)
            }
            "true" => {
                if !is_self_closing {
                    let _ = self.read_text_until_close("true");
                }
                Ok(PlistValue::Other)
            }
            "false" => {
                if !is_self_closing {
                    let _ = self.read_text_until_close("false");
                }
                Ok(PlistValue::Other)
            }
            other => {
                if !is_self_closing {
                    let _ = self.read_text_until_close(other)?;
                }
                Ok(PlistValue::Other)
            }
        }
    }
}

fn unescape_xml_entities(raw: &str) -> String {
    raw.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

/// Parses a Tower XML `bookmarks-v2.plist` or `bookmarks.plist` without adding
/// an XML or plist crate dependency.
pub fn parse_tower_bookmarks_plist(text: &str) -> Result<Vec<ParsedRepoTuple>, String> {
    if text.starts_with("bplist") {
        return Err("unsupported binary plist format".to_owned());
    }
    let mut parser = XmlPlistParser::new(text);
    // Find `<plist ...>` root tag.
    loop {
        let Some((tag, closing, self_closing)) = parser.next_tag()? else {
            return Err("missing <plist> root element".to_owned());
        };
        if !closing && tag == "plist" {
            if self_closing {
                return Ok(Vec::new());
            }
            break;
        }
    }
    let root = parser.parse_value(0)?;
    let mut out = Vec::new();
    collect_tower_plist_nodes(&root, None, 0, &mut out);
    Ok(out)
}

fn collect_tower_plist_nodes(
    node: &PlistValue,
    group: Option<&str>,
    depth: usize,
    out: &mut Vec<ParsedRepoTuple>,
) {
    if depth > MAX_PLIST_DEPTH || out.len() >= MAX_YAML_LIST_ITEMS {
        return;
    }
    match node {
        PlistValue::Array(items) => {
            for item in items {
                collect_tower_plist_nodes(item, group, depth + 1, out);
            }
        }
        PlistValue::Dict(_) => {
            let name = node
                .get_str("name")
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let raw_path = node
                .get_str("fileURL")
                .or_else(|| node.get_str("fileUrl"))
                .or_else(|| node.get_str("path"))
                .or_else(|| node.get_str("repositoryURL"))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(raw) = raw_path {
                out.push((
                    raw.to_owned(),
                    name.map(str::to_owned),
                    group.map(str::to_owned),
                ));
            }
            if let Some(children) = node.get("children") {
                let next_group = if raw_path.is_none() {
                    name.or(group)
                } else {
                    group
                };
                collect_tower_plist_nodes(children, next_group, depth + 1, out);
            }
            if let Some(bookmarks) = node.get("bookmarks") {
                collect_tower_plist_nodes(bookmarks, group, depth + 1, out);
            }
        }
        _ => {}
    }
}

fn scan_github_desktop(home: &Path, appdata: Option<&Path>, acc: &mut Accumulator) {
    let mut roots = vec![
        home.join("Library/Application Support/GitHub Desktop"),
        home.join(".config/GitHub Desktop"),
    ];
    if let Some(ad) = appdata {
        roots.push(ad.join("GitHub Desktop"));
    }
    for root in dedup_paths(roots) {
        if !root.is_dir() {
            continue;
        }
        let repos_before = acc.repositories.len();
        for file_name in [
            "repositories.json",
            "local-repositories.json",
            "window-state.json",
            "Preferences",
        ] {
            let candidate = root.join(file_name);
            if path_exists_or_symlink(&candidate) {
                scan_github_desktop_json_file(&candidate, acc);
            }
        }
        let indexed_db = root.join("IndexedDB");
        if acc.repositories.len() == repos_before && indexed_db.is_dir() {
            acc.record_source(&indexed_db);
            acc.warnings.push(format!(
                "GitHub Desktop stores repositories in binary IndexedDB ({}); export a JSON repository list or select a custom path to import",
                indexed_db.display()
            ));
        }
    }
}

fn scan_github_desktop_json_file(path: &Path, acc: &mut Accumulator) {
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
    collect_github_desktop_entries(&val, None, 0, acc);
}

fn collect_github_desktop_entries(
    val: &Value,
    group: Option<&str>,
    depth: usize,
    acc: &mut Accumulator,
) {
    if depth > 12 {
        return;
    }
    match val {
        Value::Array(arr) => {
            for item in arr {
                match item {
                    Value::String(s) => acc.push_repo(s, None, "github_desktop", group),
                    _ => collect_github_desktop_entries(item, group, depth + 1, acc),
                }
            }
        }
        Value::Object(obj) => {
            let local_group = obj
                .get("owner")
                .and_then(|o| {
                    o.get("login")
                        .and_then(Value::as_str)
                        .or_else(|| o.as_str())
                })
                .or_else(|| obj.get("group").and_then(Value::as_str))
                .or(group);
            if let Some(raw_path) = obj
                .get("path")
                .or_else(|| obj.get("localPath"))
                .or_else(|| obj.get("lastSelectedRepositoryPath"))
                .and_then(Value::as_str)
            {
                let name = obj.get("name").and_then(Value::as_str);
                acc.push_repo(raw_path, name, "github_desktop", local_group);
            }
            for key in [
                "repositories",
                "localRepositories",
                "recentRepositories",
                "lastSelectedRepository",
            ] {
                if let Some(sub) = obj.get(key) {
                    collect_github_desktop_entries(sub, local_group, depth + 1, acc);
                }
            }
        }
        _ => {}
    }
}

/// Resolves Waylode's user MCP configuration file (`<config_dir>/mcp.json`).
pub fn default_waylode_mcp_config_path() -> Result<PathBuf, CommandError> {
    crate::tool_config::default_config_dir()
        .map(|dir| dir.join("mcp.json"))
        .ok_or_else(|| CommandError::plain("Could not determine Waylode user config directory"))
}

/// Validates, deduplicates, redacts, and atomically applies selected MCP
/// servers into Waylode's user `mcp.json`.
pub fn apply_imported_mcp_servers(
    servers: Vec<ImportedMcpEntry>,
) -> Result<ApplyMcpServersResult, CommandError> {
    let path = default_waylode_mcp_config_path()?;
    apply_imported_mcp_servers_to_path(&path, &servers)
}

/// Applies selected MCP servers to an explicit target path (used by
/// [`apply_imported_mcp_servers`] and hermetic unit tests).
pub fn apply_imported_mcp_servers_to_path(
    path: &Path,
    servers: &[ImportedMcpEntry],
) -> Result<ApplyMcpServersResult, CommandError> {
    if servers.is_empty() {
        return Err(CommandError::plain(
            "Select at least one MCP server to apply",
        ));
    }
    if servers.len() > MAX_MCP_APPLY_BATCH {
        return Err(CommandError::plain(format!(
            "Cannot apply more than {MAX_MCP_APPLY_BATCH} MCP servers at once"
        )));
    }

    let mut root = read_waylode_mcp_config_for_write(path).map_err(CommandError::plain)?;
    let servers_map = match root.get_mut("mcpServers") {
        Some(Value::Object(map)) => map,
        Some(_) => {
            return Err(CommandError::plain(format!(
                "{} has a non-object `mcpServers` field",
                path.display()
            )));
        }
        None => {
            root.insert(
                "mcpServers".to_owned(),
                Value::Object(serde_json::Map::new()),
            );
            match root.get_mut("mcpServers") {
                Some(Value::Object(map)) => map,
                _ => unreachable!(),
            }
        }
    };

    let mut result = ApplyMcpServersResult {
        config_path: path.display().to_string(),
        applied_count: 0,
        skipped_count: 0,
        renamed_count: 0,
        outcomes: Vec::with_capacity(servers.len()),
    };
    let mut dirty = false;

    for raw in servers {
        let name = validate_mcp_server_name(&raw.name).map_err(CommandError::plain)?;
        let command = validate_mcp_command(&raw.command).map_err(CommandError::plain)?;
        let args = validate_mcp_args(&raw.args).map_err(CommandError::plain)?;
        let source = raw.source.trim().to_owned();

        let candidate_val = serde_json::json!({
            "command": command,
            "args": args,
        });

        if let Some(existing) = servers_map.get(&name) {
            if mcp_server_matches(existing, &command, &args) {
                result.skipped_count += 1;
                result.outcomes.push(AppliedMcpServerOutcome {
                    original_name: name.clone(),
                    saved_name: name,
                    source,
                    status: "skipped_duplicate".to_owned(),
                });
                continue;
            }
            // Existing entry differs: pick a conflict-safe name without overwriting.
            let renamed = pick_conflict_safe_mcp_name(servers_map, &name, &source);
            servers_map.insert(renamed.clone(), candidate_val);
            result.applied_count += 1;
            result.renamed_count += 1;
            dirty = true;
            result.outcomes.push(AppliedMcpServerOutcome {
                original_name: name,
                saved_name: renamed,
                source,
                status: "renamed".to_owned(),
            });
        } else {
            servers_map.insert(name.clone(), candidate_val);
            result.applied_count += 1;
            dirty = true;
            result.outcomes.push(AppliedMcpServerOutcome {
                original_name: name.clone(),
                saved_name: name,
                source,
                status: "added".to_owned(),
            });
        }
    }

    if dirty {
        write_waylode_mcp_config_atomic(path, &root).map_err(CommandError::plain)?;
    }
    Ok(result)
}

fn validate_mcp_server_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("MCP server name cannot be empty".to_owned());
    }
    if trimmed.len() > MAX_MCP_NAME_LEN {
        return Err(format!(
            "MCP server name '{trimmed}' exceeds {MAX_MCP_NAME_LEN} characters"
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(format!(
            "MCP server name '{trimmed}' contains invalid control characters"
        ));
    }
    Ok(trimmed.to_owned())
}

fn validate_mcp_command(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("MCP server command cannot be empty".to_owned());
    }
    if trimmed.len() > MAX_MCP_COMMAND_LEN {
        return Err(format!(
            "MCP server command exceeds {MAX_MCP_COMMAND_LEN} characters"
        ));
    }
    if trimmed.chars().any(|c| c == '\0' || c == '\n' || c == '\r') {
        return Err("MCP server command contains invalid control characters".to_owned());
    }
    Ok(crate::ledger::redact::text(trimmed))
}

fn validate_mcp_args(args: &[String]) -> Result<Vec<String>, String> {
    if args.len() > MAX_MCP_ARGS_COUNT {
        return Err(format!(
            "MCP server has more than {MAX_MCP_ARGS_COUNT} arguments"
        ));
    }
    let mut out = Vec::with_capacity(args.len());
    for arg in args {
        if arg.contains('\0') {
            return Err("MCP server argument contains NUL byte".to_owned());
        }
        out.push(crate::ledger::redact::text(arg));
    }
    Ok(out)
}

fn mcp_server_matches(existing: &Value, command: &str, args: &[String]) -> bool {
    let existing_cmd = existing
        .get("command")
        .or_else(|| existing.get("url"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if existing_cmd != command {
        return false;
    }
    let existing_args: Vec<&str> = existing
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    existing_args.len() == args.len()
        && existing_args
            .iter()
            .zip(args.iter())
            .all(|(a, b)| *a == b.as_str())
}

fn pick_conflict_safe_mcp_name(
    existing: &serde_json::Map<String, Value>,
    base_name: &str,
    source: &str,
) -> String {
    let slug: String = source
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-');
    if !slug.is_empty() {
        let with_source = format!("{base_name}-{slug}");
        if !existing.contains_key(&with_source) {
            return with_source;
        }
    }
    let mut n = 2usize;
    loop {
        let candidate = if !slug.is_empty() {
            format!("{base_name}-{slug}-{n}")
        } else {
            format!("{base_name}-{n}")
        };
        if !existing.contains_key(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

fn ensure_non_symlink_parent(path: &Path) -> Result<(), String> {
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(());
    };
    match std::fs::symlink_metadata(parent) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "Refusing to write under symlinked directory {}",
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

fn read_waylode_mcp_config_for_write(
    path: &Path,
) -> Result<serde_json::Map<String, Value>, String> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::Map::new()),
        Err(e) => Err(format!("could not inspect {}: {e}", path.display())),
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(format!(
                    "Refusing to overwrite symlinked or non-regular file at {}",
                    path.display()
                ));
            }
            let raw = read_bounded(path)?;
            if raw.trim().is_empty() {
                return Ok(serde_json::Map::new());
            }
            match serde_json::from_str::<Value>(&raw) {
                Ok(Value::Object(map)) => Ok(map),
                Ok(_) => Err(format!("{} is not a JSON object", path.display())),
                Err(e) => Err(format!("{} is not valid JSON: {e}", path.display())),
            }
        }
    }
}

fn write_waylode_mcp_config_atomic(
    path: &Path,
    root: &serde_json::Map<String, Value>,
) -> Result<(), String> {
    ensure_non_symlink_parent(path)?;
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!(
                "Refusing to overwrite symlinked or non-regular file at {}",
                path.display()
            ));
        }
    }
    let mut text = serde_json::to_string_pretty(root)
        .map_err(|e| format!("could not serialize {}: {e}", path.display()))?;
    text.push('\n');
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("mcp.json");
    let tmp = parent.join(format!(".{file_name}.waylode-tmp-{}", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)
        .map_err(|e| format!("could not create {}: {e}", tmp.display()))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("could not write {}: {e}", tmp.display())
        })?;
    drop(file);
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("could not replace {}: {e}", path.display())
    })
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
    }

    #[test]
    fn scans_fork_sublime_merge_lazygit_tower_and_github_desktop_fixtures() {
        let home = tempfile::tempdir().unwrap();
        let appdata = tempfile::tempdir().unwrap();
        let repos = tempfile::tempdir().unwrap();

        let repo_fork = repos.path().join("fork-api");
        let repo_fork_grp = repos.path().join("fork-web");
        let repo_smerge = repos.path().join("smerge-core");
        let repo_lazy = repos.path().join("lazy-cli");
        let repo_tower = repos.path().join("tower-ios");
        let repo_ghd = repos.path().join("ghd-docs");
        for p in [
            &repo_fork,
            &repo_fork_grp,
            &repo_smerge,
            &repo_lazy,
            &repo_tower,
            &repo_ghd,
        ] {
            std::fs::create_dir_all(p).unwrap();
        }
        let quoted = |p: &Path| serde_json::to_string(&p.to_string_lossy()).unwrap();

        // 1. Fork repositories.json (macOS path)
        let fork_dir = home
            .path()
            .join("Library/Application Support/com.DanPristupov.Fork");
        std::fs::create_dir_all(&fork_dir).unwrap();
        let fork_json = format!(
            r#"{{
                "repositories": [{{ "path": {}, "name": "Fork API" }}],
                "groups": [{{ "name": "Frontend", "repositories": [{{ "path": {} }}] }}]
            }}"#,
            quoted(&repo_fork),
            quoted(&repo_fork_grp)
        );
        std::fs::write(fork_dir.join("repositories.json"), &fork_json).unwrap();

        // 2. Sublime Merge Session.sublime_session (Linux path)
        let smerge_dir = home.path().join(".config/sublime-merge/Local");
        std::fs::create_dir_all(&smerge_dir).unwrap();
        let smerge_json = format!(
            r#"{{
                "recent": [{}],
                "windows": [{{ "name": "Main", "tabs": [{{ "path": {}, "title": "Core" }}] }}]
            }}"#,
            quoted(&repo_smerge),
            quoted(&repo_smerge)
        );
        std::fs::write(smerge_dir.join("Session.sublime_session"), &smerge_json).unwrap();

        // 3. lazygit state.yml (Linux XDG path)
        let lazy_dir = home.path().join(".local/state/lazygit");
        std::fs::create_dir_all(&lazy_dir).unwrap();
        let lazy_yaml = format!(
            "lastupdatecheck: 0\nrecentrepos:\n  - {} # active repo\n  - \"/nonexistent/old\"\nstartuppopupversion: 5\n",
            repo_lazy.display()
        );
        std::fs::write(lazy_dir.join("state.yml"), &lazy_yaml).unwrap();

        // 4. Tower bookmarks-v2.plist (macOS XML plist with folder group)
        let tower_dir = home
            .path()
            .join("Library/Application Support/com.fournova.Tower3");
        std::fs::create_dir_all(&tower_dir).unwrap();
        let tower_url = url::Url::from_file_path(&repo_tower).unwrap();
        let tower_plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>children</key>
  <array>
    <dict>
      <key>name</key>
      <string>Mobile &amp; Apps</string>
      <key>type</key>
      <integer>1</integer>
      <key>children</key>
      <array>
        <dict>
          <key>name</key>
          <string>Tower iOS</string>
          <key>fileURL</key>
          <string>{}</string>
          <key>type</key>
          <integer>2</integer>
        </dict>
      </array>
    </dict>
  </array>
</dict>
</plist>"#,
            tower_url.as_str()
        );
        std::fs::write(tower_dir.join("bookmarks-v2.plist"), &tower_plist).unwrap();

        // 5. GitHub Desktop repositories.json (Windows APPDATA path)
        let ghd_dir = appdata.path().join("GitHub Desktop");
        std::fs::create_dir_all(&ghd_dir).unwrap();
        let ghd_json = format!(
            r#"{{ "repositories": [{{ "path": {}, "name": "Docs", "owner": {{ "login": "waylode" }} }}] }}"#,
            quoted(&repo_ghd)
        );
        std::fs::write(ghd_dir.join("repositories.json"), &ghd_json).unwrap();

        let preview = preview_workspace_imports_with_roots(
            Some(home.path()),
            Some(appdata.path()),
            ImportSourceFilter::All,
            None,
        )
        .unwrap();

        assert!(preview.warnings.is_empty(), "{:?}", preview.warnings);
        assert!(preview.repositories.iter().any(|r| r.source == "fork"
            && r.name == "Fork API"
            && r.path == repo_fork.to_string_lossy()
            && r.exists));
        assert!(preview.repositories.iter().any(|r| r.source == "fork"
            && r.group.as_deref() == Some("Frontend")
            && r.path == repo_fork_grp.to_string_lossy()));
        assert!(preview
            .repositories
            .iter()
            .any(|r| r.source == "sublime_merge" && r.path == repo_smerge.to_string_lossy()));
        assert!(preview
            .repositories
            .iter()
            .any(|r| r.source == "lazygit" && r.path == repo_lazy.to_string_lossy() && r.exists));
        assert!(preview.repositories.iter().any(|r| r.source == "tower"
            && r.name == "Tower iOS"
            && r.group.as_deref() == Some("Mobile & Apps")
            && r.path == repo_tower.to_string_lossy()));
        assert!(preview
            .repositories
            .iter()
            .any(|r| r.source == "github_desktop"
                && r.name == "Docs"
                && r.group.as_deref() == Some("waylode")
                && r.path == repo_ghd.to_string_lossy()));

        // Verify individual source filters work.
        for (raw, expected_source) in [
            ("fork", "fork"),
            ("sublime_merge", "sublime_merge"),
            ("lazygit", "lazygit"),
            ("tower", "tower"),
            ("github_desktop", "github_desktop"),
        ] {
            let filter = ImportSourceFilter::parse(Some(raw)).unwrap();
            let filtered = preview_workspace_imports_with_roots(
                Some(home.path()),
                Some(appdata.path()),
                filter,
                None,
            )
            .unwrap();
            assert!(
                !filtered.repositories.is_empty()
                    && filtered
                        .repositories
                        .iter()
                        .all(|r| r.source == expected_source),
                "filter {raw}: {:?}",
                filtered.repositories
            );
        }

        // Non-destructive check: external files remained byte-identical.
        assert_eq!(
            std::fs::read_to_string(fork_dir.join("repositories.json")).unwrap(),
            fork_json
        );
        assert_eq!(
            std::fs::read_to_string(tower_dir.join("bookmarks-v2.plist")).unwrap(),
            tower_plist
        );
    }

    #[test]
    fn binary_plist_and_github_desktop_indexeddb_emit_warnings_without_failing_scan() {
        let home = tempfile::tempdir().unwrap();

        let tower_dir = home
            .path()
            .join("Library/Application Support/com.fournova.Tower3");
        std::fs::create_dir_all(&tower_dir).unwrap();
        std::fs::write(
            tower_dir.join("bookmarks-v2.plist"),
            b"bplist00\x00\x01binary",
        )
        .unwrap();

        let ghd_idb = home
            .path()
            .join(".config/GitHub Desktop/IndexedDB/file__0.indexeddb.leveldb");
        std::fs::create_dir_all(&ghd_idb).unwrap();
        std::fs::write(ghd_idb.join("000003.ldb"), b"\x00\x01\x02").unwrap();

        let preview = preview_workspace_imports_with_roots(
            Some(home.path()),
            None,
            ImportSourceFilter::All,
            None,
        )
        .unwrap();

        assert!(
            preview
                .warnings
                .iter()
                .any(|w| w.contains("binary plist") && w.contains("custom path")),
            "{:?}",
            preview.warnings
        );
        assert!(
            preview
                .warnings
                .iter()
                .any(|w| w.contains("IndexedDB") && w.contains("custom path")),
            "{:?}",
            preview.warnings
        );
    }

    #[test]
    fn gitkraken_extracts_workspaces_bookmarks_and_redacted_profile_metadata() {
        let home = tempfile::tempdir().unwrap();
        let repos = tempfile::tempdir().unwrap();
        let ws_repo = repos.path().join("ws-service");
        let bm_repo = repos.path().join("bm-tool");
        let ext_ws_repo = repos.path().join("ext-ws-lib");
        std::fs::create_dir_all(&ws_repo).unwrap();
        std::fs::create_dir_all(&bm_repo).unwrap();
        std::fs::create_dir_all(&ext_ws_repo).unwrap();
        let quoted = |p: &Path| serde_json::to_string(&p.to_string_lossy()).unwrap();

        let profile_dir = home.path().join(".gitkraken/profiles/corp");
        let ws_dir = profile_dir.join("workspaces");
        std::fs::create_dir_all(&ws_dir).unwrap();

        let cfg = format!(
            r#"{{
                "profileName": "Corp",
                "userName": "Ada Lovelace",
                "userEmail": "ada@example.com",
                "sshPrivateKey": "/Users/ada/.ssh/id_ed25519",
                "useLocalAgent": true,
                "bookmarks": [{{ "path": {}, "name": "Bookmark Tool" }}],
                "workspaces": [{{
                    "name": "Platform",
                    "repositories": [{{ "path": {}, "name": "Service" }}]
                }}]
            }}"#,
            quoted(&bm_repo),
            quoted(&ws_repo)
        );
        std::fs::write(profile_dir.join("config"), &cfg).unwrap();

        let ext_ws = format!(
            r#"{{ "name": "Shared Libs", "repositories": [{}] }}"#,
            quoted(&ext_ws_repo)
        );
        std::fs::write(ws_dir.join("shared.json"), &ext_ws).unwrap();

        // Also test a profile whose SSH field accidentally contains PEM key material.
        let pem_profile = home.path().join(".gitkraken/profiles/pem");
        std::fs::create_dir_all(&pem_profile).unwrap();
        std::fs::write(
            pem_profile.join("config"),
            r#"{
                "profileName": "LeakCheck",
                "sshPrivateKey": "-----BEGIN OPENSSH PRIVATE KEY-----\nSECRETKEYDATA\n-----END OPENSSH PRIVATE KEY-----"
            }"#,
        )
        .unwrap();

        let preview = preview_workspace_imports_with_roots(
            Some(home.path()),
            None,
            ImportSourceFilter::GitKraken,
            None,
        )
        .unwrap();

        assert!(preview.warnings.is_empty(), "{:?}", preview.warnings);
        assert!(preview.repositories.iter().any(|r| r.source == "gitkraken"
            && r.path == bm_repo.to_string_lossy()
            && r.group.as_deref() == Some("Corp / Bookmarks")));
        assert!(preview.repositories.iter().any(|r| r.source == "gitkraken"
            && r.path == ws_repo.to_string_lossy()
            && r.group.as_deref() == Some("Corp / Platform")));
        assert!(preview.repositories.iter().any(|r| r.source == "gitkraken"
            && r.path == ext_ws_repo.to_string_lossy()
            && r.group.as_deref() == Some("corp / Shared Libs")));

        let corp = preview
            .gitkraken_profiles
            .iter()
            .find(|p| p.profile_name == "Corp")
            .expect("Corp profile metadata present");
        assert_eq!(corp.git_user_name.as_deref(), Some("Ada Lovelace"));
        assert_eq!(corp.git_user_email.as_deref(), Some("ada@example.com"));
        assert_eq!(
            corp.ssh_key_path.as_deref(),
            Some("/Users/ada/.ssh/id_ed25519")
        );
        assert_eq!(corp.use_local_ssh_agent, Some(true));
        assert!(corp.workspace_names.contains(&"Platform".to_owned()));

        let leak = preview
            .gitkraken_profiles
            .iter()
            .find(|p| p.profile_name == "LeakCheck")
            .expect("LeakCheck profile present");
        assert_eq!(leak.ssh_key_path.as_deref(), Some("<redacted-ssh-key>"));
    }

    #[test]
    fn enforces_max_import_file_bytes_and_refuses_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let oversized = dir.path().join(".config/lazygit/state.yml");
        std::fs::create_dir_all(oversized.parent().unwrap()).unwrap();
        let big = vec![b'a'; (MAX_IMPORT_FILE_BYTES as usize) + 64];
        std::fs::write(&oversized, big).unwrap();

        let preview = preview_workspace_imports_with_roots(
            Some(dir.path()),
            None,
            ImportSourceFilter::Lazygit,
            None,
        )
        .unwrap();
        assert!(
            preview
                .warnings
                .iter()
                .any(|w| w.contains("exceeds") && w.contains("import cap")),
            "{:?}",
            preview.warnings
        );

        #[cfg(unix)]
        {
            let target = dir.path().join("real-fork.json");
            std::fs::write(&target, r#"{ "repositories": ["/tmp/example"] }"#).unwrap();
            let fork_dir = dir.path().join(".config/Fork");
            std::fs::create_dir_all(&fork_dir).unwrap();
            let link = fork_dir.join("repositories.json");
            std::os::unix::fs::symlink(&target, &link).unwrap();

            let sym_preview = preview_workspace_imports_with_roots(
                Some(dir.path()),
                None,
                ImportSourceFilter::Fork,
                None,
            )
            .unwrap();
            assert!(sym_preview.repositories.is_empty());
            assert!(
                sym_preview.warnings.iter().any(|w| w.contains("symlink")),
                "{:?}",
                sym_preview.warnings
            );
        }
    }

    #[test]
    fn apply_mcp_servers_deduplicates_renames_redacts_and_refuses_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("waylode/mcp.json");

        // Pre-seed an existing user entry for "waylode" with different args.
        std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
        std::fs::write(
            &cfg_path,
            r#"{
  "mcpServers": {
    "waylode": { "command": "waylode-mcp", "args": ["--custom"] },
    "devmap": { "command": "devmap", "args": ["mcp"] }
  }
}"#,
        )
        .unwrap();

        let incoming = vec![
            // Exact duplicate of existing "devmap" -> skipped_duplicate
            ImportedMcpEntry {
                name: "devmap".to_owned(),
                command: "devmap".to_owned(),
                args: vec!["mcp".to_owned()],
                source: "claude_code".to_owned(),
            },
            // Name collision with different args -> conflict-safe rename, never overwrite!
            ImportedMcpEntry {
                name: "waylode".to_owned(),
                command: "waylode-mcp".to_owned(),
                args: vec!["--read-only".to_owned()],
                source: "codex".to_owned(),
            },
            // New server with secret token in args -> redacted via ledger::redact::text
            ImportedMcpEntry {
                name: "linear".to_owned(),
                command: "npx".to_owned(),
                args: vec![
                    "-y".to_owned(),
                    "--api-key".to_owned(),
                    "sk-proj-secret1234567890abcdef".to_owned(),
                ],
                source: "cursor".to_owned(),
            },
        ];

        let res = apply_imported_mcp_servers_to_path(&cfg_path, &incoming).unwrap();
        assert_eq!(res.applied_count, 2);
        assert_eq!(res.skipped_count, 1);
        assert_eq!(res.renamed_count, 1);
        assert_eq!(res.outcomes[0].status, "skipped_duplicate");
        assert_eq!(res.outcomes[1].status, "renamed");
        assert_eq!(res.outcomes[1].saved_name, "waylode-codex");
        assert_eq!(res.outcomes[2].status, "added");

        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        // Original user "waylode" entry must be untouched.
        assert_eq!(
            written
                .pointer("/mcpServers/waylode/args/0")
                .and_then(Value::as_str),
            Some("--custom")
        );
        // Renamed entry is present.
        assert_eq!(
            written
                .pointer("/mcpServers/waylode-codex/args/0")
                .and_then(Value::as_str),
            Some("--read-only")
        );
        // Secret was redacted.
        let linear_args = written
            .pointer("/mcpServers/linear/args")
            .and_then(Value::as_array)
            .unwrap();
        assert!(
            !linear_args
                .iter()
                .any(|v| v.as_str().unwrap_or_default().contains("sk-proj-secret")),
            "secret leaked into written mcp.json: {linear_args:?}"
        );

        #[cfg(unix)]
        {
            let real = dir.path().join("real-target.json");
            std::fs::write(&real, "{}").unwrap();
            let sym = dir.path().join("sym-mcp.json");
            std::os::unix::fs::symlink(&real, &sym).unwrap();
            let err = apply_imported_mcp_servers_to_path(&sym, &incoming).unwrap_err();
            assert!(
                err.message().to_lowercase().contains("symlink"),
                "{}",
                err.message()
            );
        }
    }
}
