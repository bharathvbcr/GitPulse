// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Read-only, non-destructive importers for migrating repositories, workspace
//! groups, and MCP server entries from VS Code / Cursor (`.code-workspace`
//! JSONC + `~/.cursor/mcp.json`), GitKraken recent profiles, GitHub Desktop
//! (its IndexedDB repository list), Sublime Merge (its session file), Claude
//! Code (`~/.claude.json`), Codex (`~/.codex/config.toml`), T3 Code (its
//! project table), Tower, Fork, and Conductor. GitHub Desktop, Sublime Merge and
//! the last four are read only when the person picks them: see
//! `ImportSourceFilter::only_when_picked`.
//!
//! Never mutates any external configuration file. Persisting selected MCP
//! server definitions writes only to Waylode's own `tools.json`.

use super::chromium_idb;
use crate::ipc_error::{CommandError, IpcError};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_IMPORT_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Only named columns of a few rows are read, so a database may be larger than a
/// file that is read whole. T3 Code keeps its threads in the same database.
const MAX_IMPORT_DB_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_IMPORT_DB_ROWS: usize = 512;
const MAX_IMPORTED_MCP_SERVERS: usize = 128;
const MAX_MCP_NAME_BYTES: usize = 128;
const MAX_MCP_COMMAND_BYTES: usize = 2048;
const MAX_MCP_ARGS: usize = 64;
const MAX_MCP_ARG_BYTES: usize = 2048;

/// Top-level key under Waylode's `tools.json` (`ToolConfig::unknown`) storing
/// user-approved MCP server definitions imported via the migration wizard.
pub const IMPORTED_MCP_SERVERS_KEY: &str = "imported_mcp_servers";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedClientSummary {
    pub id: String,
    pub label: String,
    pub detected: bool,
    pub repositories: usize,
    pub mcp_servers: usize,
    pub warnings: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceImportPreview {
    pub scanned_sources: Vec<String>,
    pub repositories: Vec<ImportedRepoEntry>,
    pub mcp_servers: Vec<ImportedMcpEntry>,
    pub warnings: Vec<String>,
    #[serde(default)]
    pub detected_clients: Vec<DetectedClientSummary>,
    #[serde(default)]
    pub existing_mcp_names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedRepoEntry {
    pub path: String,
    pub name: String,
    pub source: String,
    pub group: Option<String>,
    /// The file (or file#group) that defines the group. Two files can use one name.
    pub group_id: Option<String>,
    pub exists: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedMcpEntry {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub source: String,
    #[serde(default)]
    pub redacted: bool,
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
    Tower,
    Fork,
    Conductor,
    T3Code,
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
            "code_workspace" | "workspace" => Ok(Self::CodeWorkspace),
            "tower" | "git-tower" | "fournova" => Ok(Self::Tower),
            "fork" | "git-fork" => Ok(Self::Fork),
            "sublime_merge" | "sublimemerge" | "smerge" => Ok(Self::SublimeMerge),
            "github_desktop" | "githubdesktop" | "gh-desktop" => Ok(Self::GitHubDesktop),
            "conductor" | "conductor-build" => Ok(Self::Conductor),
            "t3_code" | "t3code" | "t3" => Ok(Self::T3Code),
            other => Err(CommandError::plain(format!(
                "Unsupported workspace import source '{other}'"
            ))),
        }
    }

    /// Sources that `All` leaves out. Opening the import window scans `All`, and
    /// that must not read more of other apps' files than the person asked for.
    fn only_when_picked(self) -> bool {
        matches!(
            self,
            Self::GitHubDesktop
                | Self::SublimeMerge
                | Self::Tower
                | Self::Fork
                | Self::Conductor
                | Self::T3Code
        )
    }

    fn includes(self, target: Self) -> bool {
        self == target || (self == Self::All && !target.only_when_picked())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpConflictPolicy {
    #[default]
    Skip,
    Rename,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchRepoImportItem {
    pub path: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpImportItem {
    pub name: String,
    #[serde(default)]
    pub target_name: Option<String>,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub source: String,
    #[serde(default)]
    pub on_conflict: McpConflictPolicy,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceImportApplyRequest {
    #[serde(default)]
    pub repositories: Vec<BatchRepoImportItem>,
    #[serde(default)]
    pub mcp_servers: Vec<McpImportItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedMcpServerEntry {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatedRepoImport {
    pub path: String,
    pub name: String,
    pub group: Option<String>,
    pub group_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedRepoImport {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedMcpImport {
    pub name: String,
    pub source: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedMcpImport {
    pub name: String,
    pub source: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceImportApplyReceipt {
    pub validated_repositories: Vec<ValidatedRepoImport>,
    pub missing_repositories: Vec<SkippedRepoImport>,
    pub imported_mcp_servers: Vec<SavedMcpServerEntry>,
    pub skipped_mcp_servers: Vec<SkippedMcpImport>,
    pub failed_mcp_servers: Vec<FailedMcpImport>,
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

/// Validates a batch of selected repositories and persists user-approved,
/// redacted MCP server definitions into Waylode's own `tools.json`.
///
/// Never modifies any external client file and never executes imported MCP commands.
#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_workspace_import_apply(
    request: WorkspaceImportApplyRequest,
) -> Result<WorkspaceImportApplyReceipt, IpcError> {
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_workspace_import_apply"), move || {
            apply_workspace_import(request)
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("workspace import apply task failed: {e}")))?
}

/// Returns true if `value` contains an unredacted credential according to
/// `dc-redact` and Waylode's contextual secret redactor.
pub fn contains_unredacted_secret(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    crate::ledger::redact::full_text(value) != value || dc_redact::contains_secret(value)
}

/// Masks credentials in a server's arguments. The list is read as one command
/// line, so the value after `--token` is a secret whatever it looks like.
fn redact_mcp_args(args: &[String]) -> Vec<String> {
    let mask = || crate::ledger::redact::REDACTED.to_owned();
    // The redactor pairs flags with values in a serialized argument list.
    let paired = serde_json::to_string(args)
        .ok()
        .map(|line| crate::ledger::redact::text(&line))
        .and_then(|line| serde_json::from_str::<Vec<String>>(&line).ok())
        .filter(|paired| paired.len() == args.len());
    // A list that could not be checked is not shown or saved.
    let Some(mut clean) = paired else {
        return args.iter().map(|_| mask()).collect();
    };
    for index in 0..clean.len() {
        match clean[index].split_once('=') {
            Some((flag, value)) if !value.is_empty() && is_short_secret_flag(flag) => {
                clean[index] = format!("{flag}={}", mask());
            }
            None if is_short_secret_flag(&clean[index]) => {
                if let Some(value) = clean.get_mut(index + 1) {
                    if !value.starts_with('-') {
                        *value = mask();
                    }
                }
            }
            _ => {}
        }
    }
    clean
        .iter()
        .map(|arg| crate::ledger::redact::full_text(arg))
        .collect()
}

/// Flags the shared table leaves out because their last word is common in
/// logs. In a server definition that is stored, `--key` names a credential.
fn is_short_secret_flag(flag: &str) -> bool {
    flag.starts_with('-')
        && !flag.ends_with("public-key")
        && matches!(
            flag.rsplit(['-', '_'])
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str(),
            "key" | "pat" | "pwd" | "pass" | "auth" | "bearer" | "credential" | "credentials"
        )
}

/// Reads previously imported MCP server definitions from Waylode's `tools.json`.
pub fn saved_mcp_servers() -> Result<Vec<SavedMcpServerEntry>, String> {
    let cfg = crate::tool_config::load()?;
    saved_mcp_servers_from_config(&cfg)
}

/// A list that is there but cannot be read is an error, not an empty list:
/// the next import would replace it.
fn saved_mcp_servers_from_config(
    cfg: &crate::tool_config::ToolConfig,
) -> Result<Vec<SavedMcpServerEntry>, String> {
    let Some(raw) = cfg.unknown.get(IMPORTED_MCP_SERVERS_KEY) else {
        return Ok(Vec::new());
    };
    serde_json::from_value::<Vec<SavedMcpServerEntry>>(raw.clone()).map_err(|e| {
        format!(
            "The MCP servers already stored in tools.json could not be read, so they were left as they are. Correct or remove \"{IMPORTED_MCP_SERVERS_KEY}\" there first: {e}"
        )
    })
}

/// Fills in the names that are taken, or warns that they are not known.
fn add_existing_mcp_names(
    preview: &mut WorkspaceImportPreview,
    saved: Result<Vec<SavedMcpServerEntry>, String>,
) {
    match saved {
        Ok(saved) => preview.existing_mcp_names = saved.into_iter().map(|s| s.name).collect(),
        Err(e) => preview.warnings.push(e),
    }
}

/// Validates selected repositories and persists selected MCP servers into
/// Waylode's own `tools.json`.
pub fn apply_workspace_import(
    request: WorkspaceImportApplyRequest,
) -> Result<WorkspaceImportApplyReceipt, CommandError> {
    let (validated_repositories, missing_repositories) =
        validate_batch_repositories(&request.repositories);
    let mut receipt = WorkspaceImportApplyReceipt {
        validated_repositories,
        missing_repositories,
        ..Default::default()
    };
    if request.mcp_servers.is_empty() {
        return Ok(receipt);
    }
    let mcp_outcome = crate::tool_config::update(|cfg| {
        let mut existing = saved_mcp_servers_from_config(cfg)?;
        let outcome = apply_mcp_imports_in_memory(&mut existing, &request.mcp_servers);
        if !outcome.0.is_empty() {
            let val = serde_json::to_value(&existing)
                .map_err(|e| format!("failed to serialize imported MCP servers: {e}"))?;
            cfg.unknown.insert(IMPORTED_MCP_SERVERS_KEY.to_owned(), val);
        }
        Ok(outcome)
    })
    .map_err(CommandError::plain)?;
    receipt.imported_mcp_servers = mcp_outcome.0;
    receipt.skipped_mcp_servers = mcp_outcome.1;
    receipt.failed_mcp_servers = mcp_outcome.2;
    Ok(receipt)
}

fn validate_batch_repositories(
    items: &[BatchRepoImportItem],
) -> (Vec<ValidatedRepoImport>, Vec<SkippedRepoImport>) {
    let mut valid = Vec::new();
    let mut missing = Vec::new();
    let mut seen_missing = BTreeSet::new();
    let mut seen_valid = BTreeSet::new();
    for item in items {
        let trimmed = item.path.trim();
        if trimmed.is_empty() {
            continue;
        }
        let path = Path::new(trimmed);
        if !path.is_dir() {
            if seen_missing.insert(trimmed.to_owned()) {
                missing.push(SkippedRepoImport {
                    path: trimmed.to_owned(),
                    reason: "Folder does not exist on disk.".to_owned(),
                });
            }
            continue;
        }
        let key = (
            trimmed.to_owned(),
            item.group_id.clone().unwrap_or_default(),
        );
        if !seen_valid.insert(key) {
            continue;
        }
        let derived_name = item
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .or_else(|| path.file_name().and_then(|n| n.to_str()).map(str::to_owned))
            .unwrap_or_else(|| trimmed.to_owned());
        valid.push(ValidatedRepoImport {
            path: trimmed.to_owned(),
            name: derived_name,
            group: item
                .group
                .as_deref()
                .map(str::trim)
                .filter(|g| !g.is_empty())
                .map(str::to_owned),
            group_id: item
                .group_id
                .as_deref()
                .map(str::trim)
                .filter(|g| !g.is_empty())
                .map(str::to_owned),
        });
    }
    (valid, missing)
}

/// Checks the name or the source of a server before it is stored.
fn validate_mcp_label(field: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("MCP server {field} cannot be empty."));
    }
    if trimmed.len() > MAX_MCP_NAME_BYTES {
        return Err(format!(
            "MCP server {field} exceeds {MAX_MCP_NAME_BYTES} bytes."
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(format!(
            "MCP server {field} cannot contain control characters."
        ));
    }
    if contains_unredacted_secret(trimmed) {
        return Err(format!(
            "MCP server {field} looks like a raw credential and was not stored."
        ));
    }
    Ok(trimmed.to_owned())
}

fn apply_mcp_imports_in_memory(
    existing: &mut Vec<SavedMcpServerEntry>,
    items: &[McpImportItem],
) -> (
    Vec<SavedMcpServerEntry>,
    Vec<SkippedMcpImport>,
    Vec<FailedMcpImport>,
) {
    let mut imported = Vec::new();
    let mut skipped = Vec::new();
    let mut failed = Vec::new();
    let mut taken: BTreeSet<String> = existing
        .iter()
        .map(|entry| entry.name.trim().to_ascii_lowercase())
        .collect();

    for item in items {
        let name = validate_mcp_label("name", &item.name);
        let source = validate_mcp_label("source", &item.source);
        let (base_name, source) = match (name, source) {
            (Ok(name), Ok(source)) => (name, source),
            (Err(err), _) | (_, Err(err)) => {
                failed.push(FailedMcpImport {
                    name: crate::ledger::redact::full_text(&item.name),
                    source: crate::ledger::redact::full_text(&item.source),
                    error: err,
                });
                continue;
            }
        };
        let command = item.command.trim();
        if command.is_empty()
            || command.len() > MAX_MCP_COMMAND_BYTES
            || command.chars().any(|c| c.is_control())
        {
            failed.push(FailedMcpImport {
                name: base_name,
                source,
                error: "MCP server command is empty, too long, or contains control characters."
                    .to_owned(),
            });
            continue;
        }
        if item.args.len() > MAX_MCP_ARGS
            || item
                .args
                .iter()
                .any(|a| a.len() > MAX_MCP_ARG_BYTES || a.chars().any(|c| c.is_control()))
        {
            failed.push(FailedMcpImport {
                name: base_name,
                source,
                error: "MCP server arguments exceed limits or contain control characters."
                    .to_owned(),
            });
            continue;
        }
        // Requirement 4: refuse to import unreviewed raw credential strings.
        if contains_unredacted_secret(command)
            || item.args.iter().any(|arg| contains_unredacted_secret(arg))
            || redact_mcp_args(&item.args) != item.args
        {
            failed.push(FailedMcpImport {
                name: base_name,
                source,
                error: "Refused to import unreviewed raw credential string; redact credentials before importing."
                    .to_owned(),
            });
            continue;
        }

        let desired_name = if let Some(ref target) = item.target_name {
            let trimmed = target.trim();
            if trimmed.is_empty() {
                base_name.clone()
            } else {
                match validate_mcp_label("name", trimmed) {
                    Ok(valid) => valid,
                    Err(err) => {
                        failed.push(FailedMcpImport {
                            name: base_name,
                            source,
                            error: err,
                        });
                        continue;
                    }
                }
            }
        } else {
            base_name.clone()
        };

        let key = desired_name.to_ascii_lowercase();
        if taken.contains(&key) {
            match item.on_conflict {
                McpConflictPolicy::Skip => {
                    skipped.push(SkippedMcpImport {
                        name: desired_name,
                        source,
                        reason: "An MCP server with this name already exists in Waylode."
                            .to_owned(),
                    });
                    continue;
                }
                McpConflictPolicy::Rename => {
                    failed.push(FailedMcpImport {
                        name: desired_name.clone(),
                        source,
                        error: format!(
                            "Renamed target '{desired_name}' also conflicts with an existing MCP server."
                        ),
                    });
                    continue;
                }
            }
        }

        if existing.len() >= MAX_IMPORTED_MCP_SERVERS {
            failed.push(FailedMcpImport {
                name: desired_name,
                source,
                error: format!("Maximum of {MAX_IMPORTED_MCP_SERVERS} saved MCP servers reached."),
            });
            continue;
        }

        let saved = SavedMcpServerEntry {
            name: desired_name,
            command: command.to_owned(),
            args: item.args.clone(),
            source,
        };
        taken.insert(key);
        existing.push(saved.clone());
        imported.push(saved);
    }

    (imported, skipped, failed)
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
    let mut preview = preview_workspace_imports_with_roots(
        home.as_deref(),
        appdata.as_deref(),
        filter,
        custom_path.map(Path::new),
    )?;
    add_existing_mcp_names(&mut preview, saved_mcp_servers());
    Ok(preview)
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
        acc.looked_for.insert("vscode");
        for user_dir in editor_user_dirs(home, appdata, "Code") {
            scan_editor_storage(&user_dir, "vscode", &mut acc);
        }
    }

    if filter.includes(ImportSourceFilter::Cursor)
        || filter.includes(ImportSourceFilter::CodeWorkspace)
    {
        acc.looked_for.insert("cursor");
        for user_dir in editor_user_dirs(home, appdata, "Cursor") {
            scan_editor_storage(&user_dir, "cursor", &mut acc);
        }
        let cursor_mcp = home.join(".cursor/mcp.json");
        if cursor_mcp.is_file() {
            scan_mcp_json_file(&cursor_mcp, "cursor", &mut acc);
        }
    }

    if filter.includes(ImportSourceFilter::GitKraken) {
        acc.looked_for.insert("gitkraken");
        scan_gitkraken(home, appdata, &mut acc);
    }

    if filter.includes(ImportSourceFilter::GitHubDesktop) {
        acc.looked_for.insert("github_desktop");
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
        acc.looked_for.insert("sublime_merge");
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
        acc.looked_for.insert("claude_code");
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
        acc.looked_for.insert("codex");
        let codex_toml = home.join(".codex/config.toml");
        if codex_toml.is_file() {
            scan_codex_toml(&codex_toml, &mut acc);
        }
    }

    if filter.includes(ImportSourceFilter::Tower) {
        acc.looked_for.insert("tower");
        scan_tower(home, appdata, &mut acc);
    }

    if filter.includes(ImportSourceFilter::Fork) {
        acc.looked_for.insert("fork");
        scan_fork(home, appdata, &mut acc);
    }

    if filter.includes(ImportSourceFilter::Conductor) {
        acc.looked_for.insert("conductor");
        scan_conductor(home, appdata, &mut acc);
    }

    if filter.includes(ImportSourceFilter::T3Code) {
        acc.looked_for.insert("t3_code");
        scan_t3_code(home, &mut acc);
    }

    Ok(acc.finish())
}

const ALL_CLIENT_SPECS: &[(&str, &str)] = &[
    ("vscode", "VS Code"),
    ("cursor", "Cursor"),
    ("gitkraken", "GitKraken"),
    ("claude_code", "Claude Code"),
    ("codex", "Codex"),
    ("tower", "Tower"),
    ("fork", "Fork"),
    ("sublime_merge", "Sublime Merge"),
    ("github_desktop", "GitHub Desktop"),
    ("conductor", "Conductor"),
    ("t3_code", "T3 Code"),
    // Files the person named, listed only when one was read.
    ("code_workspace", "Workspace file"),
    ("custom", "Custom file"),
];

#[derive(Default)]
struct Accumulator {
    scanned_sources: BTreeSet<String>,
    /// Tools this scan looked for. One it did not look for is not "not found".
    looked_for: BTreeSet<&'static str>,
    detected_sources: BTreeSet<String>,
    source_warnings: BTreeMap<String, usize>,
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

    fn record_detected(&mut self, source: &str) {
        self.detected_sources.insert(source.to_owned());
    }

    fn push_warning_for(&mut self, source: &str, msg: String) {
        *self.source_warnings.entry(source.to_owned()).or_insert(0) += 1;
        self.warnings.push(msg);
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
        self.record_detected(source);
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
        let raw_command = command.trim();
        let command = crate::ledger::redact::full_text(raw_command);
        let clean_args = redact_mcp_args(&args);
        self.push_redacted_mcp(ImportedMcpEntry {
            name: name.trim().to_owned(),
            redacted: command != raw_command || clean_args != args,
            command,
            args: clean_args,
            source: source.to_owned(),
        });
    }

    fn push_redacted_mcp(&mut self, entry: ImportedMcpEntry) {
        if entry.name.is_empty() || entry.command.is_empty() {
            return;
        }
        self.record_detected(&entry.source);
        if self.seen_mcps.insert((
            entry.source.clone(),
            entry.name.clone(),
            entry.command.clone(),
        )) {
            self.mcp_servers.push(entry);
        }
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

        let mut repo_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for r in &repositories {
            *repo_counts.entry(r.source.as_str()).or_insert(0) += 1;
        }
        let mut mcp_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for m in &mcp_servers {
            *mcp_counts.entry(m.source.as_str()).or_insert(0) += 1;
        }
        let detected_clients = ALL_CLIENT_SPECS
            .iter()
            .map(|(id, label)| {
                let repos = repo_counts.get(id).copied().unwrap_or(0);
                let mcps = mcp_counts.get(id).copied().unwrap_or(0);
                let warns = self.source_warnings.get(*id).copied().unwrap_or(0);
                let detected =
                    self.detected_sources.contains(*id) || repos > 0 || mcps > 0 || warns > 0;
                DetectedClientSummary {
                    id: (*id).to_owned(),
                    label: (*label).to_owned(),
                    detected,
                    repositories: repos,
                    mcp_servers: mcps,
                    warnings: warns,
                }
            })
            .filter(|client| client.detected || self.looked_for.contains(client.id.as_str()))
            .collect();

        WorkspaceImportPreview {
            scanned_sources: self.scanned_sources.into_iter().collect(),
            repositories,
            mcp_servers,
            warnings: self.warnings,
            detected_clients,
            existing_mcp_names: Vec::new(),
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

/// The tool a file the person named belongs to, from its own name and the folder
/// it is in. Other words in the path say nothing: a checkout can be in a folder
/// called `fork` or `code`.
fn infer_custom_source(path: &Path) -> Option<&'static str> {
    let lower = |part: Option<&std::ffi::OsStr>| {
        part.and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
    };
    let name = lower(path.file_name());
    let parent = path.parent();
    let folder = lower(parent.and_then(Path::file_name));
    let above = lower(parent.and_then(Path::parent).and_then(Path::file_name));
    match (folder.as_str(), name.as_str()) {
        ("com.fournova.tower3" | "com.fournova.tower2" | "com.fournova.tower", _)
        | ("tower", "bookmarks.json" | "bookmarks.xml")
        | (_, "bookmarks-v2.plist") => Some("tower"),
        ("com.danpristupov.fork", _) | ("fork", "repositories.json" | "workspace.json") => {
            Some("fork")
        }
        ("com.conductor.app" | ".conductor", _) | (_, "conductor.db") => Some("conductor"),
        (_, "statev2.sqlite") => Some("t3_code"),
        ("userdata", "state.sqlite") if above == ".t3" => Some("t3_code"),
        _ if path.to_string_lossy().contains("cursor") => Some("cursor"),
        _ => None,
    }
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
    let lower_name = name.to_ascii_lowercase();
    if lower_name.ends_with(".code-workspace") {
        scan_code_workspace_file(path, "code_workspace", acc);
    } else if lower_name.ends_with(".plist") || lower_name.ends_with(".xml") {
        let source = infer_custom_source(path).unwrap_or("custom");
        scan_tower_plist_file(path, source, acc);
    } else if lower_name.ends_with(".sublime_session") {
        scan_sublime_session(path, acc);
    } else if lower_name.ends_with(".sublime-project") || lower_name.ends_with(".sublime-workspace")
    {
        scan_sublime_project_file(path, acc);
    } else if lower_name.ends_with(".db")
        || lower_name.ends_with(".sqlite")
        || lower_name.ends_with(".sqlite3")
    {
        let source = infer_custom_source(path).unwrap_or("custom");
        scan_sqlite_client_db(path, source, acc);
    } else if lower_name == "config.toml" {
        scan_codex_toml(path, acc);
    } else if lower_name == ".claude.json" {
        scan_claude_json(path, acc);
    } else if lower_name.ends_with(".json") {
        let source = infer_custom_source(path).unwrap_or("claude_code");
        scan_generic_client_json(path, source, acc);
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
            Err(err) => acc.push_warning_for(
                source,
                format!("Could not parse {}: {err}", storage_json.display()),
            ),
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
            acc.push_warning_for(source, e);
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
        Err(err) => {
            acc.push_warning_for(source, format!("Could not parse {}: {err}", path.display()))
        }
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
            acc.push_warning_for(source, e);
            return;
        }
    };
    let val: Value = match serde_json::from_str(&strip_jsonc(&text)) {
        Ok(v) => v,
        Err(e) => {
            acc.push_warning_for(source, format!("Could not parse {}: {e}", path.display()));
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
        push_mcp_spec(name, spec, source, acc);
    }
}

fn push_mcp_spec(name: &str, spec: &Value, source: &str, acc: &mut Accumulator) {
    if spec.get("disabled").and_then(Value::as_bool) == Some(true)
        || spec.get("enabled").and_then(Value::as_bool) == Some(false)
    {
        return;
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

fn scan_claude_json(path: &Path, acc: &mut Accumulator) {
    acc.record_source(path);
    let text = match read_bounded(path) {
        Ok(t) => t,
        Err(e) => {
            acc.push_warning_for("claude_code", e);
            return;
        }
    };
    let val: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            acc.push_warning_for(
                "claude_code",
                format!("Could not parse {}: {e}", path.display()),
            );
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
            acc.push_warning_for("gitkraken", e);
            return;
        }
    };
    let val: Value = match serde_json::from_str(&strip_jsonc(&text)) {
        Ok(v) => v,
        Err(e) => {
            acc.push_warning_for(
                "gitkraken",
                format!("Could not parse {}: {e}", path.display()),
            );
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
    acc.record_detected("github_desktop");
    let found = match chromium_idb::read_store(&list, "Database", "repositories") {
        Ok(found) => found,
        Err(error) => {
            acc.push_warning_for("github_desktop", format!(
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
        acc.push_warning_for(
            "github_desktop",
            format!("GitHub Desktop entries that could not be read: {unreadable}"),
        );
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
    acc.record_detected("sublime_merge");
    // A folder's name can be any bytes on Linux, and is stored as it is. One
    // that is not text must not hide the rest.
    let text = match read_bounded_bytes(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) => {
            acc.push_warning_for("sublime_merge", error);
            return;
        }
    };
    let session: Session = match serde_json::from_str(&text) {
        Ok(session) => session,
        Err(error) => {
            acc.push_warning_for(
                "sublime_merge",
                format!(
                    "Could not parse {}: line {}, column {}",
                    path.display(),
                    error.line(),
                    error.column()
                ),
            );
            return;
        }
    };
    let tabs = session.windows.into_iter().flat_map(|window| window.tabs);
    let mut unreadable = BTreeSet::new();
    for repository in session.recent.into_iter().chain(tabs) {
        let Some(path) = repository.path else {
            continue;
        };
        // Its real name is lost, and what replaced it can be another folder's.
        if path.contains(char::REPLACEMENT_CHARACTER) {
            unreadable.insert(path);
            continue;
        }
        let path = if cfg!(windows) {
            sublime_windows_path(path)
        } else {
            path
        };
        acc.push_repo(&path, None, "sublime_merge", None);
    }
    if !unreadable.is_empty() {
        acc.push_warning_for(
            "sublime_merge",
            format!(
                "Sublime Merge repositories whose folder name is not valid text: {}",
                unreadable.len()
            ),
        );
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
            acc.push_warning_for("codex", e);
            return;
        }
    };
    let (repos, mcps) = parse_codex_toml(&text);
    for r in repos {
        acc.push_repo(&r, None, "codex", None);
    }
    for m in mcps {
        acc.push_redacted_mcp(m);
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
            let clean_cmd = crate::ledger::redact::full_text(&command);
            let args = redact_mcp_args(&spec.args);
            let redacted = clean_cmd != command || args != spec.args;
            Some(ImportedMcpEntry {
                name,
                command: clean_cmd,
                args,
                source: "codex".to_owned(),
                redacted,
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

fn composite_group_id(file: &Path, group_name: &str) -> PathBuf {
    PathBuf::from(format!("{}#{}", file.display(), group_name.trim()))
}

// ---------------------------------------------------------------------------
// Client scanners for Tower, Fork, Conductor, T3 Code, and Sublime Merge
// project files (all read-only and size-bounded)
// ---------------------------------------------------------------------------

fn app_support_dirs(
    home: &Path,
    appdata: Option<&Path>,
    mac_dir: &str,
    linux_dir: &str,
    win_dir: &str,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    dirs.push(home.join("Library/Application Support").join(mac_dir));
    dirs.push(home.join(".config").join(linux_dir));
    if let Some(ad) = appdata {
        dirs.push(ad.join(win_dir));
    }
    dirs
}

// --- 1. Tower ---

fn scan_tower(home: &Path, appdata: Option<&Path>, acc: &mut Accumulator) {
    let mut candidates = vec![
        home.join("Library/Application Support/com.fournova.Tower3/bookmarks-v2.plist"),
        home.join("Library/Application Support/com.fournova.Tower3/bookmarks.plist"),
        home.join("Library/Application Support/com.fournova.Tower3/bookmarks.json"),
        home.join("Library/Application Support/com.fournova.Tower2/bookmarks.plist"),
        home.join("Library/Application Support/com.fournova.Tower/bookmarks.plist"),
    ];
    if let Some(ad) = appdata {
        candidates.push(ad.join("fournova/Tower/bookmarks.json"));
        candidates.push(ad.join("fournova/Tower/bookmarks.xml"));
        candidates.push(ad.join("fournova/Tower/bookmarks-v2.plist"));
    }
    for path in candidates {
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if ext == "json" {
            scan_generic_client_json(&path, "tower", acc);
        } else {
            scan_tower_plist_file(&path, "tower", acc);
        }
    }
}

/// Reads a property list in the shape of Tower's bookmarks.
fn scan_tower_plist_file(path: &Path, source: &str, acc: &mut Accumulator) {
    acc.record_source(path);
    acc.record_detected(source);
    let bytes = match read_bounded_bytes(path) {
        Ok(b) => b,
        Err(e) => {
            acc.push_warning_for(source, e);
            return;
        }
    };
    if bytes.starts_with(b"bplist") {
        acc.push_warning_for(
            source,
            format!(
                "Bookmarks at {} use binary plist format; convert to XML with `plutil -convert xml1` or supply a JSON export via custom path",
                path.display()
            ),
        );
        return;
    }
    let text = match String::from_utf8(bytes) {
        Ok(t) => t,
        Err(e) => {
            acc.push_warning_for(
                source,
                format!("Could not read bookmarks {}: {e}", path.display()),
            );
            return;
        }
    };
    match parse_xml_plist_root(&text) {
        Ok(root) => {
            let mut folders = ClientFolders {
                file: path,
                client: "Tower",
                seen: BTreeMap::new(),
            };
            extract_tower_plist_node(&root, &mut folders, source, None, acc);
        }
        Err(err) => acc.push_warning_for(
            source,
            format!("Could not parse bookmarks {}: {err}", path.display()),
        ),
    }
}

#[derive(Debug, Clone)]
enum PlistValue {
    Dict(Vec<(String, PlistValue)>),
    Array(Vec<PlistValue>),
    String(String),
    /// Read past and not kept: numbers, booleans, dates and data.
    Other,
}

impl PlistValue {
    fn dict_get(&self, key: &str) -> Option<&PlistValue> {
        let PlistValue::Dict(entries) = self else {
            return None;
        };
        entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            PlistValue::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[PlistValue]> {
        match self {
            PlistValue::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }
}

fn decode_xml_entities(input: &str) -> String {
    // `&amp;` last: `&amp;lt;` is the text `&lt;`.
    input
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

struct XmlPlistParser<'a> {
    src: &'a str,
    pos: usize,
    depth: usize,
}

impl<'a> XmlPlistParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            depth: 0,
        }
    }

    fn skip_ws_and_prolog(&mut self) {
        loop {
            while self.pos < self.src.len() && self.src.as_bytes()[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
            let rest = &self.src[self.pos..];
            if rest.starts_with("<?") {
                if let Some(end) = rest.find("?>") {
                    self.pos += end + 2;
                    continue;
                }
            } else if rest.starts_with("<!--") {
                if let Some(end) = rest.find("-->") {
                    self.pos += end + 3;
                    continue;
                }
            } else if rest.starts_with("<!DOCTYPE") || rest.starts_with("<!doctype") {
                if let Some(end) = rest.find('>') {
                    self.pos += end + 1;
                    continue;
                }
            }
            break;
        }
    }

    fn next_tag(&mut self) -> Result<(String, bool, bool), String> {
        self.skip_ws_and_prolog();
        let rest = &self.src[self.pos..];
        if !rest.starts_with('<') {
            return Err("expected XML tag".to_owned());
        }
        let close_idx = rest
            .find('>')
            .ok_or_else(|| "unterminated XML tag".to_owned())?;
        let raw_inner = rest[1..close_idx].trim();
        self.pos += close_idx + 1;
        let is_closing = raw_inner.starts_with('/');
        let is_self_closing = raw_inner.ends_with('/');
        let trimmed = raw_inner
            .trim_start_matches('/')
            .trim_end_matches('/')
            .trim();
        let tag_name = trimmed
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_owned();
        Ok((tag_name, is_closing, is_self_closing))
    }

    fn read_text_until_close(&mut self, tag: &str) -> Result<String, String> {
        let end_marker = format!("</{tag}>");
        let rest = &self.src[self.pos..];
        let idx = rest
            .find(&end_marker)
            .ok_or_else(|| format!("missing closing </{tag}> tag"))?;
        let text = decode_xml_entities(&rest[..idx]);
        self.pos += idx + end_marker.len();
        Ok(text)
    }

    fn parse_value(&mut self) -> Result<PlistValue, String> {
        if self.depth > 64 {
            return Err("XML plist nesting limit exceeded".to_owned());
        }
        let (tag, is_closing, is_self_closing) = self.next_tag()?;
        if is_closing {
            return Err(format!("unexpected closing tag </{tag}>"));
        }
        self.depth += 1;
        let result = match tag.as_str() {
            "dict" => {
                if is_self_closing {
                    Ok(PlistValue::Dict(Vec::new()))
                } else {
                    let mut entries = Vec::new();
                    loop {
                        self.skip_ws_and_prolog();
                        if self.src[self.pos..].starts_with("</dict>") {
                            self.pos += "</dict>".len();
                            break;
                        }
                        let (ktag, kclose, kself) = self.next_tag()?;
                        if kclose && ktag == "dict" {
                            break;
                        }
                        if ktag != "key" || kclose {
                            return Err(format!("expected <key> inside <dict>, found <{ktag}>"));
                        }
                        let key = if kself {
                            String::new()
                        } else {
                            self.read_text_until_close("key")?
                        };
                        let val = self.parse_value()?;
                        entries.push((key, val));
                    }
                    Ok(PlistValue::Dict(entries))
                }
            }
            "array" => {
                if is_self_closing {
                    Ok(PlistValue::Array(Vec::new()))
                } else {
                    let mut items = Vec::new();
                    loop {
                        self.skip_ws_and_prolog();
                        if self.src[self.pos..].starts_with("</array>") {
                            self.pos += "</array>".len();
                            break;
                        }
                        if self.pos >= self.src.len() {
                            return Err("unterminated <array>".to_owned());
                        }
                        items.push(self.parse_value()?);
                    }
                    Ok(PlistValue::Array(items))
                }
            }
            "string" => {
                if is_self_closing {
                    Ok(PlistValue::String(String::new()))
                } else {
                    Ok(PlistValue::String(self.read_text_until_close("string")?))
                }
            }
            other => {
                if !is_self_closing {
                    let _ = self.read_text_until_close(other)?;
                }
                Ok(PlistValue::Other)
            }
        };
        self.depth -= 1;
        result
    }
}

fn parse_xml_plist_root(text: &str) -> Result<PlistValue, String> {
    let mut parser = XmlPlistParser::new(text);
    let (tag, is_closing, is_self_closing) = parser.next_tag()?;
    if tag != "plist" || is_closing {
        return Err("missing root <plist> element".to_owned());
    }
    if is_self_closing {
        return Ok(PlistValue::Dict(Vec::new()));
    }
    parser.parse_value()
}

/// A folder's name is repeated for each repository in it, so a long one is cut.
const CLIENT_FOLDER_CHARS: usize = 200;

/// A folder in another Git client's list.
struct ClientFolder {
    name: String,
    /// The client's file, the client's own id of the folder or else a count, the
    /// folder around this one, and its name.
    /// Folders are told apart by it, and the import window shows the last two
    /// parts of it when two groups have one name.
    id: PathBuf,
}

struct ClientFolders<'a> {
    file: &'a Path,
    /// What a folder at the top is said to be in.
    client: &'a str,
    /// How many folders had each name inside a folder of each name.
    seen: BTreeMap<(String, String), i64>,
}

impl ClientFolders<'_> {
    /// `own_id` is the id that the client gives the folder. It stays the same when
    /// the client writes its file in another order, which a count does not.
    fn folder(&mut self, own_id: Option<i64>, name: &str, around: Option<&str>) -> ClientFolder {
        let name: String = name.chars().take(CLIENT_FOLDER_CHARS).collect();
        let around: String = around
            .unwrap_or(self.client)
            .chars()
            .take(CLIENT_FOLDER_CHARS)
            .collect();
        // A separator in a name would add a part.
        let part = |name: &str| name.replace(['/', '\\'], "_");
        let (around, last) = (part(&around), part(&name));
        let number = own_id.unwrap_or_else(|| {
            let count = self.seen.entry((around.clone(), last.clone())).or_default();
            *count += 1;
            *count
        });
        let file = self.file.display();
        let id = PathBuf::from(format!("{file}/{number}/{around}/{last}"));
        ClientFolder { name, id }
    }
}

fn extract_tower_plist_node(
    node: &PlistValue,
    folders: &mut ClientFolders,
    source: &str,
    current_group: Option<&ClientFolder>,
    acc: &mut Accumulator,
) {
    match node {
        PlistValue::Array(items) => {
            for item in items {
                extract_tower_plist_node(item, folders, source, current_group, acc);
            }
        }
        PlistValue::Dict(_) => {
            let name = node
                .dict_get("name")
                .or_else(|| node.dict_get("title"))
                .and_then(PlistValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let raw_path = node
                .dict_get("fileURL")
                .or_else(|| node.dict_get("fileUrl"))
                .or_else(|| node.dict_get("path"))
                .or_else(|| node.dict_get("repositoryPath"))
                .and_then(PlistValue::as_str);

            if let Some(raw) = raw_path {
                let group = current_group.map(|g| (g.name.as_str(), g.id.as_path()));
                acc.push_repo(raw, name, source, group);
            }

            if let Some(children) = node
                .dict_get("children")
                .or_else(|| node.dict_get("bookmarks"))
                .and_then(PlistValue::as_array)
            {
                let inside = name.filter(|_| raw_path.is_none()).map(|name| {
                    folders.folder(None, name, current_group.map(|folder| folder.name.as_str()))
                });
                let next_group = inside.as_ref().or(current_group);
                for child in children {
                    extract_tower_plist_node(child, folders, source, next_group, acc);
                }
            }
        }
        _ => {}
    }
}

// --- 2. Fork ---

fn scan_fork(home: &Path, appdata: Option<&Path>, acc: &mut Accumulator) {
    for dir in app_support_dirs(home, appdata, "com.DanPristupov.Fork", "Fork", "Fork") {
        for filename in ["repositories.json", "workspace.json"] {
            let file = dir.join(filename);
            if file.is_file() {
                scan_generic_client_json(&file, "fork", acc);
            }
        }
    }
}

/// Reads Fork's own layout: the folders are in `categories`, and a repository or
/// a folder names the one it is in by its `parentId`. Public tools that read the
/// file describe it so. False means that `list` is laid out in another way.
fn scan_fork_categories(list: &Value, file: &Path, acc: &mut Accumulator) -> bool {
    let rows = |key: &str| list.get(key).and_then(Value::as_array);
    let (Some(categories), Some(repositories)) = (rows("categories"), rows("repositories")) else {
        return false;
    };
    // Fork's own list is flat. One with folders in it is another file that has both keys.
    let is_folder = |row: &Value| {
        let holds = |key: &&str| row.get(key).is_some_and(|v| v.is_array() || v.is_object());
        row.get("path").is_none() && GENERIC_FOLDER_KEYS.iter().any(holds)
    };
    if repositories.iter().any(is_folder) {
        return false;
    }
    let text = |row: &'_ Value, key: &str| -> Option<String> {
        let text = row.get(key)?.as_str()?.trim();
        (!text.is_empty()).then(|| text.to_owned())
    };
    let categories: BTreeMap<i64, (Option<String>, Option<i64>)> = categories
        .iter()
        .filter_map(|row| {
            let parent = row.get("parentId").and_then(Value::as_i64);
            Some((row.get("id")?.as_i64()?, (text(row, "name"), parent)))
        })
        .collect();
    // The nearest folder with a name, from `id` up. A damaged file can hold a loop.
    let named = |mut id: Option<i64>| {
        for _ in 0..FORK_FOLDER_DEPTH {
            let current = id?;
            let (name, parent) = categories.get(&current)?;
            if let Some(name) = name {
                return Some((current, name.as_str(), *parent));
            }
            id = *parent;
        }
        None
    };
    let mut folders = ClientFolders {
        file,
        client: "Fork",
        seen: BTreeMap::new(),
    };
    let mut groups: BTreeMap<i64, ClientFolder> = BTreeMap::new();
    let mut unreadable = 0;
    for row in repositories {
        let Some(path) = text(row, "path") else {
            unreadable += 1;
            continue;
        };
        let parent = row.get("parentId").and_then(Value::as_i64);
        let group = named(parent).map(|(id, name, around)| {
            &*groups.entry(id).or_insert_with(|| {
                folders.folder(Some(id), name, named(around).map(|(_, name, _)| name))
            })
        });
        acc.push_repo(
            &path,
            text(row, "name").as_deref(),
            "fork",
            group.map(|group| (group.name.as_str(), group.id.as_path())),
        );
    }
    if unreadable > 0 {
        acc.push_warning_for(
            "fork",
            format!("Fork repositories that could not be read: {unreadable}"),
        );
    }
    true
}

/// How many folders without a name are looked past for one that has it.
const FORK_FOLDER_DEPTH: usize = 64;

// --- 3. Sublime Merge project files (its session has its own reader) ---

fn scan_sublime_project_file(path: &Path, acc: &mut Accumulator) {
    acc.record_source(path);
    acc.record_detected("sublime_merge");
    let text = match read_bounded(path) {
        Ok(t) => t,
        Err(e) => {
            acc.push_warning_for("sublime_merge", e);
            return;
        }
    };
    let val: Value = match serde_json::from_str(&strip_jsonc(&text)) {
        Ok(v) => v,
        Err(e) => {
            acc.push_warning_for(
                "sublime_merge",
                format!("Could not parse {}: {e}", path.display()),
            );
            return;
        }
    };
    let base_dir = path.parent();
    if let Some(folders) = val.get("folders").and_then(Value::as_array) {
        let project_group = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty());
        let group_id = project_group.map(|g| composite_group_id(path, g));
        let group = project_group.zip(group_id.as_deref());
        for folder in folders {
            if let Some(raw) = folder.get("path").and_then(Value::as_str) {
                if let Some(resolved) = normalize_repo_path(raw, base_dir) {
                    acc.push_resolved_repo(
                        &resolved,
                        folder.get("name").and_then(Value::as_str),
                        "sublime_merge",
                        group,
                    );
                }
            }
        }
    }
}

// --- 4. Conductor ---

fn scan_conductor(home: &Path, appdata: Option<&Path>, acc: &mut Accumulator) {
    let mut dirs = app_support_dirs(home, appdata, "com.conductor.app", "conductor", "Conductor");
    dirs.push(home.join(".conductor"));
    for dir in dirs {
        if !dir.is_dir() {
            continue;
        }
        for filename in [
            "config.json",
            "workspaces.json",
            "repos.json",
            "repositories.json",
            "mcp.json",
        ] {
            let file = dir.join(filename);
            if file.is_file() {
                scan_generic_client_json(&file, "conductor", acc);
            }
        }
        for db_name in ["conductor.db", "state.db", "workspace.sqlite"] {
            let db_path = dir.join(db_name);
            if db_path.is_file() {
                scan_sqlite_client_db(&db_path, "conductor", acc);
            }
        }
    }
}

// --- 5. T3 Code ---

/// Reads the projects T3 Code lists: the `projection_projects` table of the
/// database that `docs/user/updating.md` in pingdotgg/t3code names. Its threads
/// are in other tables, which are not read. Versions before 0.1.0 used the
/// second name, and an update leaves that file behind.
fn scan_t3_code(home: &Path, acc: &mut Accumulator) {
    let data = home.join(".t3").join("userdata");
    let database = ["statev2.sqlite", "state.sqlite"]
        .iter()
        .map(|name| data.join(name))
        .find(|path| path.is_file());
    if let Some(database) = database {
        scan_sqlite_client_db(&database, "t3_code", acc);
    }
}

// --- Shared generic JSON & read-only immutable SQLite scanners ---

fn scan_generic_client_json(path: &Path, source: &str, acc: &mut Accumulator) {
    acc.record_source(path);
    acc.record_detected(source);
    let text = match read_bounded(path) {
        Ok(t) => t,
        Err(e) => {
            acc.push_warning_for(source, e);
            return;
        }
    };
    let val: Value = match serde_json::from_str(&strip_jsonc(&text)) {
        Ok(v) => v,
        Err(e) => {
            acc.push_warning_for(source, format!("Could not parse {}: {e}", path.display()));
            return;
        }
    };
    if source == "fork" && scan_fork_categories(&val, path, acc) {
        return;
    }
    extract_mcp_servers_map(&val, source, acc);
    extract_mcp_servers_snake_or_array(&val, source, acc);
    extract_generic_repo_tree(&val, path, source, None, acc, 0);
}

fn extract_mcp_servers_snake_or_array(val: &Value, source: &str, acc: &mut Accumulator) {
    match val.get("mcp_servers") {
        Some(Value::Object(map)) => {
            for (name, spec) in map {
                push_mcp_spec(name, spec, source, acc);
            }
        }
        Some(Value::Array(specs)) => {
            for spec in specs {
                if let Some(name) = spec.get("name").and_then(Value::as_str) {
                    push_mcp_spec(name, spec, source, acc);
                }
            }
        }
        _ => {}
    }
}

/// The fields that can hold more repositories or folders.
const GENERIC_FOLDER_KEYS: [&str; 10] = [
    "repositories",
    "gitHubRepositories",
    "repos",
    "projects",
    "workspaces",
    "groups",
    "folders",
    "bookmarks",
    "children",
    "recentRepos",
];

fn extract_generic_repo_tree(
    val: &Value,
    file: &Path,
    source: &str,
    current_group: Option<&str>,
    acc: &mut Accumulator,
    depth: usize,
) {
    if depth > 16 {
        return;
    }
    match val {
        Value::String(s) => {
            let gid = current_group.map(|g| composite_group_id(file, g));
            acc.push_repo(s, None, source, current_group.zip(gid.as_deref()));
        }
        Value::Array(items) => {
            for item in items {
                extract_generic_repo_tree(item, file, source, current_group, acc, depth + 1);
            }
        }
        Value::Object(map) => {
            let item_name = map
                .get("name")
                .or_else(|| map.get("alias"))
                .or_else(|| map.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let explicit_group = map
                .get("group")
                .or_else(|| map.get("workspace"))
                .or_else(|| map.get("workspaceName"))
                .or_else(|| map.get("folderName"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let raw_path = map
                .get("path")
                .or_else(|| map.get("repoPath"))
                .or_else(|| map.get("rootPath"))
                .or_else(|| map.get("root_path"))
                .or_else(|| map.get("directory"))
                .or_else(|| map.get("fileURL"))
                .and_then(Value::as_str);

            if let Some(raw) = raw_path {
                let effective_group = explicit_group.or(current_group);
                let gid = effective_group.map(|g| composite_group_id(file, g));
                acc.push_repo(raw, item_name, source, effective_group.zip(gid.as_deref()));
            }

            let child_group = if raw_path.is_none() {
                explicit_group.or(item_name).or(current_group)
            } else {
                explicit_group.or(current_group)
            };

            for key in GENERIC_FOLDER_KEYS {
                if let Some(child) = map.get(key) {
                    if let Value::Object(proj_map) = child {
                        for (k, v) in proj_map {
                            if k.starts_with('/') || k.contains(":\\") || k.starts_with("file://") {
                                let gid = child_group.map(|g| composite_group_id(file, g));
                                acc.push_repo(k, None, source, child_group.zip(gid.as_deref()));
                                extract_mcp_servers_map(v, source, acc);
                                extract_mcp_servers_snake_or_array(v, source, acc);
                            } else {
                                extract_generic_repo_tree(v, file, source, Some(k), acc, depth + 1);
                            }
                        }
                    } else {
                        extract_generic_repo_tree(child, file, source, child_group, acc, depth + 1);
                    }
                }
            }
        }
        _ => {}
    }
}

fn scan_sqlite_client_db(path: &Path, source: &str, acc: &mut Accumulator) {
    acc.record_source(path);
    acc.record_detected(source);
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => {
            acc.push_warning_for(source, format!("open {}: {e}", path.display()));
            return;
        }
    };
    if meta.len() > MAX_IMPORT_DB_BYTES {
        acc.push_warning_for(
            source,
            format!(
                "{} exceeds {} bytes import cap",
                path.display(),
                MAX_IMPORT_DB_BYTES
            ),
        );
        return;
    }
    // The database is opened as it is on disk, so that nothing is written beside
    // it. What the app has only put in its write-ahead log is not in that.
    let mut log = path.as_os_str().to_owned();
    log.push("-wal");
    if std::fs::metadata(&log).is_ok_and(|log| log.len() > 0) {
        acc.push_warning_for(
            source,
            format!(
                "Recent changes in {} are not included. Quit the app that uses it, then preview again.",
                path.display()
            ),
        );
    }
    let Ok(mut uri) = url::Url::from_file_path(path) else {
        acc.push_warning_for(
            source,
            format!(
                "Could not construct read-only SQLite URI for {}",
                path.display()
            ),
        );
        return;
    };
    uri.set_query(Some("immutable=1"));
    let conn = match Connection::open_with_flags(
        uri.as_str(),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    ) {
        Ok(c) => c,
        Err(e) => {
            acc.push_warning_for(
                source,
                format!("Could not open SQLite store {}: {e}", path.display()),
            );
            return;
        }
    };

    let tables: Vec<String> = match conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table'")
        .and_then(|mut stmt| {
            stmt.query_map([], |row| row.get::<_, String>(0))
                .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
        }) {
        Ok(t) => t,
        Err(e) => {
            acc.push_warning_for(
                source,
                format!("Could not inspect SQLite schema {}: {e}", path.display()),
            );
            return;
        }
    };

    for table in &tables {
        let lower = table.to_ascii_lowercase();
        let lists_repositories = matches!(
            lower.as_str(),
            "repositories" | "repos" | "projects" | "workspaces" | "projection_projects"
        );
        if !lists_repositories && !matches!(lower.as_str(), "mcp_servers" | "mcpservers") {
            continue;
        }
        let cols = match sqlite_table_columns(&conn, table) {
            Ok(cols) => cols,
            Err(e) => {
                acc.push_warning_for(
                    source,
                    format!("Could not read {table} in {}: {e}", path.display()),
                );
                continue;
            }
        };
        if lists_repositories {
            let path_col = [
                "path",
                "root_path",
                "repo_path",
                "directory",
                "workspace_root",
            ]
            .iter()
            .find(|c| cols.iter().any(|col| col.eq_ignore_ascii_case(c)))
            .copied();
            let Some(path_col) = path_col else {
                continue;
            };
            let name_col = ["name", "title", "alias"]
                .iter()
                .find(|c| cols.iter().any(|col| col.eq_ignore_ascii_case(c)))
                .copied();
            let group_col = ["group_name", "workspace_name", "group", "workspace"]
                .iter()
                .find(|c| cols.iter().any(|col| col.eq_ignore_ascii_case(c)))
                .copied();

            let live = if cols
                .iter()
                .any(|col| col.eq_ignore_ascii_case("deleted_at"))
            {
                " WHERE \"deleted_at\" IS NULL"
            } else {
                ""
            };
            let (rows, problems) = read_client_rows(
                &conn,
                path,
                table,
                [Some(path_col), name_col, group_col],
                live,
                MAX_IMPORT_DB_ROWS,
            );
            for problem in problems {
                acc.push_warning_for(source, problem);
            }
            for [raw_path, name, group] in rows {
                let Some(raw_path) = raw_path else {
                    continue;
                };
                let gid = group.as_deref().map(|g| composite_group_id(path, g));
                acc.push_repo(
                    &raw_path,
                    name.as_deref(),
                    source,
                    group.as_deref().zip(gid.as_deref()),
                );
            }
        } else {
            let name_col = ["name", "id"]
                .iter()
                .find(|c| cols.iter().any(|col| col.eq_ignore_ascii_case(c)))
                .copied();
            let cmd_col = ["command", "url"]
                .iter()
                .find(|c| cols.iter().any(|col| col.eq_ignore_ascii_case(c)))
                .copied();
            let (Some(name_col), Some(cmd_col)) = (name_col, cmd_col) else {
                continue;
            };
            let args_col = ["args", "arguments"]
                .iter()
                .find(|c| cols.iter().any(|col| col.eq_ignore_ascii_case(c)))
                .copied();
            let (rows, problems) = read_client_rows(
                &conn,
                path,
                table,
                [Some(name_col), Some(cmd_col), args_col],
                "",
                MAX_IMPORTED_MCP_SERVERS,
            );
            for problem in problems {
                acc.push_warning_for(source, problem);
            }
            let mut without_args = 0;
            for [name, command, args] in rows {
                let (Some(name), Some(command)) = (name, command) else {
                    continue;
                };
                let args = match args.as_deref().map(str::trim) {
                    None | Some("") => Vec::new(),
                    Some(raw) => serde_json::from_str::<Vec<String>>(raw).unwrap_or_else(|_| {
                        without_args += 1;
                        Vec::new()
                    }),
                };
                acc.push_mcp(&name, &command, args, source);
            }
            if without_args > 0 {
                acc.push_warning_for(
                    source,
                    format!(
                        "{without_args} entries of {table} in {} are listed without their arguments, which could not be read",
                        path.display()
                    ),
                );
            }
        }
    }
}

/// Reads up to `limit` rows of three text columns; a column the table does not
/// have is `None`. Also says what was left out, so that a table that could not
/// be read does not look like an empty one.
fn read_client_rows(
    conn: &Connection,
    path: &Path,
    table: &str,
    columns: [Option<&str>; 3],
    filter: &str,
    limit: usize,
) -> (Vec<[Option<String>; 3]>, Vec<String>) {
    let [first, second, third] =
        columns.map(|c| c.map_or_else(|| "NULL".to_owned(), |c| format!("\"{c}\"")));
    let query = format!(
        "SELECT {first}, {second}, {third} FROM \"{}\"{filter} LIMIT {}",
        table.replace('"', "\"\""),
        limit + 1
    );
    let mut found: Vec<[Option<String>; 3]> = Vec::new();
    let mut seen = 0;
    let mut unreadable = 0;
    let mut truncated = false;
    let outcome = conn.prepare(&query).and_then(|mut stmt| {
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            if seen == limit {
                truncated = true;
                break;
            }
            seen += 1;
            match (row.get(0), row.get(1), row.get(2)) {
                (Ok(a), Ok(b), Ok(c)) => found.push([a, b, c]),
                _ => unreadable += 1,
            }
        }
        Ok(())
    });
    let mut problems = Vec::new();
    if let Err(e) = outcome {
        problems.push(format!("Could not read {table} in {}: {e}", path.display()));
    }
    if truncated {
        problems.push(format!(
            "Only the first {limit} entries of {table} in {} are listed",
            path.display()
        ));
    }
    if unreadable > 0 {
        problems.push(format!(
            "{unreadable} entries of {table} in {} could not be read and are not listed",
            path.display()
        ));
    }
    (found, problems)
}

fn sqlite_table_columns(conn: &Connection, table: &str) -> rusqlite::Result<Vec<String>> {
    let escaped = table.replace('"', "\"\"");
    let query = format!("PRAGMA table_info(\"{escaped}\")");
    let mut stmt = conn.prepare(&query)?;
    let names = stmt.query_map([], |row| row.get::<_, String>(1))?;
    names.collect()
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
                "previous_commit_messages": ["a withheld message"],
                "search": { "history": ["a withheld search"] },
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
        assert!(!serde_json::to_string(&found).unwrap().contains("withheld"));
        assert_eq!(preview(Some(&data)), found, "its folder can be named");
        assert_eq!(preview(Some(&file)), found, "and its file");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);

        // `caf\xe9` in place of `gone`, as a folder from an old disk can be.
        let mut bytes = text.clone().into_bytes();
        while let Some(at) = bytes.windows(4).position(|name| name == b"gone") {
            bytes[at..at + 4].copy_from_slice(b"caf\xe9");
        }
        std::fs::write(&file, bytes).unwrap();
        // A folder that has the name such bytes are shown as is not that one.
        std::fs::create_dir_all(entry("caf\u{fffd}")).unwrap();
        let odd = preview(None);
        let mut paths: Vec<_> = odd.repositories.into_iter().map(|row| row.path).collect();
        paths.sort();
        let mut expected = [entry("café 日本"), entry("only-open")];
        expected.sort();
        assert_eq!(paths, expected);
        assert_eq!(odd.warnings.len(), 1);
        assert!(odd.warnings[0].ends_with(": 1"), "{:?}", odd.warnings);

        // An error that quoted the value would show it.
        std::fs::write(&file, r#"{ "recent": "a withheld message" }"#).unwrap();
        let damaged = preview(None);
        assert!(damaged.repositories.is_empty());
        assert_eq!(damaged.warnings.len(), 1);
        assert!(!damaged.warnings[0].contains("withheld"));
    }

    #[test]
    fn tower_folders_with_one_name_stay_apart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("bookmarks-v2.plist");
        let repo = |name: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            let url = url::Url::from_file_path(&path).unwrap();
            format!("<dict><key>fileURL</key><string>{url}</string></dict>")
        };
        let folder = |name: &str, children: String| {
            format!("<dict><key>name</key><string>{name}</string><key>children</key><array>{children}</array></dict>")
        };
        let text = [
            folder("Acme", folder("Web", repo("a"))),
            folder("Beta", folder("Web", repo("b") + &folder("", repo("c")))),
            folder("Web", repo("d")),
            folder("Web", repo("e")),
        ]
        .concat();
        let text = format!("<plist><dict><key>children</key><array>{text}</array></dict></plist>");
        std::fs::write(&file, text).unwrap();

        let mut acc = Accumulator::default();
        scan_tower_plist_file(&file, "tower", &mut acc);
        assert!(acc.warnings.is_empty(), "{:?}", acc.warnings);
        let file = file.display();
        let found: Vec<_> = acc
            .repositories
            .iter()
            .map(|row| (row.group.as_deref(), row.group_id.clone().unwrap()))
            .collect();
        let web = |rest: &str| (Some("Web"), format!("{file}/{rest}/Web"));
        // A folder without a name is part of the one around it.
        assert_eq!(
            found,
            [
                web("1/Acme"),
                web("1/Beta"),
                web("1/Beta"),
                web("1/Tower"),
                web("2/Tower")
            ]
        );
    }

    #[test]
    fn fork_repositories_keep_the_folders_they_are_in() {
        let dir = tempfile::tempdir().unwrap();
        // In one piece, as the scan has it: Windows keeps a `/` it is given.
        let data = dir
            .path()
            .join("Library/Application Support")
            .join("com.DanPristupov.Fork");
        std::fs::create_dir_all(&data).unwrap();
        let file = data.join("repositories.json");
        let place = |name: &str| dir.path().join(name).display().to_string();
        let repository = |name: &str, parent: Value| serde_json::json!({ "id": 100, "name": name, "path": place(name), "parentId": parent });
        let folder = |id: i64, name: &str, parent: Value| serde_json::json!({ "id": id, "name": name, "parentId": parent });
        let text = serde_json::json!({
            "categories": [
                folder(1, "Acme", Value::Null),
                folder(2, "Web", 1.into()),
                folder(3, "Beta", Value::Null),
                folder(4, "Web", 3.into()),
                folder(5, "Web", 3.into()),
                folder(6, " ", 4.into()),
                // A loop, which only a damaged file has.
                folder(7, "", 8.into()),
                folder(8, "", 7.into()),
                folder(9, "Empty", Value::Null),
            ],
            "repositories": [
                repository("a", 2.into()),
                repository("b", 4.into()),
                repository("c", 4.into()),
                repository("d", 5.into()),
                repository("e", 6.into()),
                repository("f", 1.into()),
                repository("loose", Value::Null),
                repository("lost", 77.into()),
                repository("loop", 7.into()),
                { "name": "no path", "parentId": 1 },
            ],
        })
        .to_string();
        std::fs::write(&file, &text).unwrap();
        let preview = |custom: Option<&Path>| {
            preview_workspace_imports_with_roots(
                Some(dir.path()),
                None,
                ImportSourceFilter::parse(Some("fork")).unwrap(),
                custom,
            )
            .unwrap()
        };

        let found = preview(None);
        assert_eq!(
            found.warnings,
            ["Fork repositories that could not be read: 1"]
        );
        let id = |rest: &str| Some(format!("{}/{rest}", file.display()));
        let mut rows: Vec<_> = found
            .repositories
            .iter()
            .map(|row| {
                assert_eq!(
                    (row.source.as_str(), &row.path),
                    ("fork", &place(&row.name))
                );
                (
                    row.name.as_str(),
                    row.group.as_deref(),
                    row.group_id.clone(),
                )
            })
            .collect();
        rows.sort();
        assert_eq!(
            rows,
            [
                ("a", Some("Web"), id("2/Acme/Web")),
                ("b", Some("Web"), id("4/Beta/Web")),
                ("c", Some("Web"), id("4/Beta/Web")),
                ("d", Some("Web"), id("5/Beta/Web")),
                ("e", Some("Web"), id("4/Beta/Web")),
                ("f", Some("Acme"), id("1/Fork/Acme")),
                ("loop", None, None),
                ("loose", None, None),
                ("lost", None, None),
            ]
        );
        assert_eq!(preview(Some(&file)).repositories, found.repositories);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);

        // A folder keeps its id when Fork writes the repositories in another order.
        let mut reversed: Value = serde_json::from_str(&text).unwrap();
        reversed["repositories"].as_array_mut().unwrap().reverse();
        std::fs::write(&file, reversed.to_string()).unwrap();
        let again = preview(None);
        let mut again: Vec<_> = again
            .repositories
            .iter()
            .map(|row| {
                (
                    row.name.as_str(),
                    row.group.as_deref(),
                    row.group_id.clone(),
                )
            })
            .collect();
        again.sort();
        assert_eq!(again, rows);

        // Both keys alone do not make it Fork's layout: here the folders hold the repositories.
        let nested = serde_json::json!({
            "categories": [],
            "repositories": [{ "name": "Mobile", "children": [{ "path": place("app") }] }],
        });
        std::fs::write(&file, nested.to_string()).unwrap();
        let nested = preview(None);
        assert!(nested.warnings.is_empty(), "{:?}", nested.warnings);
        let nested: Vec<_> = nested
            .repositories
            .iter()
            .map(|row| (row.path.as_str(), row.group.as_deref()))
            .collect();
        assert_eq!(nested, [(place("app").as_str(), Some("Mobile"))]);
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

    #[test]
    fn scans_the_added_clients_read_only_with_groups_and_mcps() {
        let home = tempfile::tempdir().unwrap();
        let repos = tempfile::tempdir().unwrap();
        let repo_tower = repos.path().join("tower-repo");
        let repo_fork = repos.path().join("fork-repo");
        let repo_smerge = repos.path().join("smerge-repo");
        let repo_cond = repos.path().join("conductor-repo");
        let repo_t3 = repos.path().join("t3-repo");
        for r in [&repo_tower, &repo_fork, &repo_smerge, &repo_cond, &repo_t3] {
            std::fs::create_dir_all(r).unwrap();
        }
        let q = |p: &Path| serde_json::to_string(&p.to_string_lossy()).unwrap();

        // 1. Tower XML plist with nested folder group
        let tower_dir = home
            .path()
            .join("Library/Application Support/com.fournova.Tower3");
        std::fs::create_dir_all(&tower_dir).unwrap();
        let tower_plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>children</key>
  <array>
    <dict>
      <key>name</key>
      <string>Platform</string>
      <key>children</key>
      <array>
        <dict>
          <key>name</key>
          <string>TowerApp</string>
          <key>fileURL</key>
          <string>{}</string>
        </dict>
      </array>
    </dict>
  </array>
</dict>
</plist>"#,
            url::Url::from_file_path(&repo_tower).unwrap().as_str()
        );
        let tower_file = tower_dir.join("bookmarks-v2.plist");
        std::fs::write(&tower_file, &tower_plist).unwrap();

        // 2. Fork repositories.json with group
        let fork_dir = home
            .path()
            .join("Library/Application Support/com.DanPristupov.Fork");
        std::fs::create_dir_all(&fork_dir).unwrap();
        let fork_json = format!(
            r#"{{ "repositories": [{{ "name": "Mobile", "children": [{{ "name": "ForkApp", "path": {} }}] }}] }}"#,
            q(&repo_fork)
        );
        let fork_file = fork_dir.join("repositories.json");
        std::fs::write(&fork_file, &fork_json).unwrap();

        // 3. Sublime Merge Session.sublime_session
        let smerge_dir = home.path().join(".config/sublime-merge/Local");
        std::fs::create_dir_all(&smerge_dir).unwrap();
        let smerge_json = format!(r#"{{ "recent": [{{ "path": {} }}] }}"#, q(&repo_smerge));
        std::fs::write(smerge_dir.join("Session.sublime_session"), &smerge_json).unwrap();

        // 4. GitHub Desktop's IndexedDB repository list
        let ghd_list = home
            .path()
            .join(".config/GitHub Desktop/IndexedDB/file__0.indexeddb.leveldb");
        super::chromium_idb::tests::unpack("unflushed", &ghd_list);

        // 5. Conductor SQLite DB + mcp.json (with secret to verify redaction)
        let cond_dir = home.path().join(".conductor");
        std::fs::create_dir_all(&cond_dir).unwrap();
        let cond_db = cond_dir.join("conductor.db");
        {
            let conn = Connection::open(&cond_db).unwrap();
            conn.execute(
                "CREATE TABLE repositories (path TEXT, name TEXT, workspace_name TEXT)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO repositories VALUES (?1, 'CondRepo', 'Agents')",
                [repo_cond.to_string_lossy().as_ref()],
            )
            .unwrap();
            conn.execute(
                "CREATE TABLE mcp_servers (name TEXT, command TEXT, args TEXT)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO mcp_servers VALUES ('cond-mcp', 'conductor-mcp', '[\"--token\", \"sk-proj-abcdefghijklmnopqrstuvwxyz123456\"]')",
                [],
            )
            .unwrap();
        }
        let cond_db_bytes = std::fs::read(&cond_db).unwrap();
        std::fs::write(
            cond_dir.join("mcp.json"),
            r#"{ "mcp_servers": [{ "name": "cond-listed", "command": "listed-mcp", "args": ["serve"] }] }"#,
        )
        .unwrap();

        // 6. T3 Code: the table and names that pingdotgg/t3code creates
        let t3_dir = home.path().join(".t3/userdata");
        std::fs::create_dir_all(&t3_dir).unwrap();
        {
            let conn = Connection::open(t3_dir.join("statev2.sqlite")).unwrap();
            conn.execute(
                "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, title TEXT NOT NULL, workspace_root TEXT NOT NULL, deleted_at TEXT)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO projection_projects VALUES ('1', 'T3Repo', ?1, NULL), ('2', 'Removed', '/code/removed', '2026-01-01')",
                [repo_t3.to_string_lossy().as_ref()],
            )
            .unwrap();
        }

        let scan = |filter| {
            preview_workspace_imports_with_roots(Some(home.path()), None, filter, None).unwrap()
        };
        let mut preview = scan(ImportSourceFilter::All);
        // Opening the window scans `All`: these six wait until they are picked.
        let asked = [
            "github_desktop",
            "sublime_merge",
            "tower",
            "fork",
            "conductor",
            "t3_code",
        ];
        assert!(
            preview.scanned_sources.is_empty(),
            "{:?}",
            preview.scanned_sources
        );
        assert!(!preview
            .repositories
            .iter()
            .any(|r| asked.contains(&r.source.as_str())));
        assert!(!preview
            .detected_clients
            .iter()
            .any(|c| asked.contains(&c.id.as_str())));
        assert_eq!(preview.detected_clients.len(), 5);
        for source in asked {
            let picked = scan(ImportSourceFilter::parse(Some(source)).unwrap());
            assert_eq!(picked.detected_clients.len(), 1, "{source}");
            preview.repositories.extend(picked.repositories);
            preview.mcp_servers.extend(picked.mcp_servers);
            preview.warnings.extend(picked.warnings);
            preview.detected_clients.extend(picked.detected_clients);
        }

        assert!(
            preview.warnings.is_empty(),
            "unexpected warnings: {:?}",
            preview.warnings
        );
        assert!(preview.repositories.iter().any(|r| r.source == "tower"
            && r.name == "TowerApp"
            && r.group.as_deref() == Some("Platform")
            && r.exists));
        assert!(preview.repositories.iter().any(|r| r.source == "fork"
            && r.name == "ForkApp"
            && r.group.as_deref() == Some("Mobile")
            && r.exists));
        assert!(preview
            .repositories
            .iter()
            .any(|r| r.source == "sublime_merge" && r.exists));
        assert!(preview
            .repositories
            .iter()
            .any(|r| r.source == "github_desktop" && r.name == "API service"));
        assert!(preview.repositories.iter().any(|r| r.source == "conductor"
            && r.name == "CondRepo"
            && r.group.as_deref() == Some("Agents")
            && r.exists));
        assert!(preview
            .repositories
            .iter()
            .any(|r| r.source == "t3_code" && r.name == "T3Repo" && r.exists));
        assert!(!preview.repositories.iter().any(|r| r.name == "Removed"));

        // Verify MCP discovery and redaction
        let cond_mcp = preview
            .mcp_servers
            .iter()
            .find(|m| m.source == "conductor" && m.name == "cond-mcp")
            .expect("conductor mcp");
        assert!(
            cond_mcp.redacted,
            "secret token in args must be flagged as redacted"
        );
        assert!(
            !cond_mcp
                .args
                .iter()
                .any(|a| a.contains("abcdefghijklmnopqrstuvwxyz123456")),
            "raw secret must be redacted: {:?}",
            cond_mcp.args
        );
        assert!(preview
            .mcp_servers
            .iter()
            .any(|m| m.source == "conductor" && m.name == "cond-listed"));

        // Every tool with something to read is marked detected
        for id in [
            "tower",
            "fork",
            "sublime_merge",
            "github_desktop",
            "conductor",
            "t3_code",
        ] {
            assert!(
                preview
                    .detected_clients
                    .iter()
                    .any(|c| c.id == id && c.detected),
                "expected client {id} to be marked detected"
            );
        }

        // Non-destructive proof: external files & SQLite DB remained byte-identical
        assert_eq!(std::fs::read_to_string(&tower_file).unwrap(), tower_plist);
        assert_eq!(std::fs::read_to_string(&fork_file).unwrap(), fork_json);
        assert_eq!(std::fs::read(&cond_db).unwrap(), cond_db_bytes);
    }

    #[test]
    fn binary_plist_leveldb_malformed_and_oversized_files_degrade_with_warnings() {
        let home = tempfile::tempdir().unwrap();

        // Tower binary plist
        let tower_dir = home
            .path()
            .join("Library/Application Support/com.fournova.Tower3");
        std::fs::create_dir_all(&tower_dir).unwrap();
        std::fs::write(tower_dir.join("bookmarks-v2.plist"), b"bplist00\x01\x02").unwrap();

        // GitHub Desktop repository list that cannot be read
        let ghd_ldb = home
            .path()
            .join(".config/GitHub Desktop/IndexedDB/file__0.indexeddb.leveldb");
        std::fs::create_dir_all(&ghd_ldb).unwrap();

        // Malformed Fork JSON
        let fork_dir = home.path().join(".config/Fork");
        std::fs::create_dir_all(&fork_dir).unwrap();
        std::fs::write(fork_dir.join("repositories.json"), "{ invalid json").unwrap();

        // Malformed Conductor SQLite, and an oversized config
        let cond_dir = home.path().join(".conductor");
        std::fs::create_dir_all(&cond_dir).unwrap();
        std::fs::write(cond_dir.join("conductor.db"), b"not a sqlite file").unwrap();
        let big = vec![b' '; (MAX_IMPORT_FILE_BYTES as usize) + 64];
        std::fs::write(cond_dir.join("config.json"), &big).unwrap();

        let mut warnings = Vec::new();
        for source in ["all", "github_desktop", "tower", "fork", "conductor"] {
            let filter = ImportSourceFilter::parse(Some(source)).unwrap();
            let found = preview_workspace_imports_with_roots(Some(home.path()), None, filter, None)
                .unwrap();
            warnings.extend(found.warnings);
        }

        assert!(warnings.iter().any(|w| w.contains("binary plist")));
        assert!(warnings
            .iter()
            .any(|w| w.contains("Could not read GitHub Desktop's repository list")));
        assert!(warnings.iter().any(|w| w.contains("Could not parse")));
        assert!(warnings.iter().any(|w| w.contains("import cap")));
        assert!(warnings.iter().any(|w| w.contains("SQLite")));
    }

    #[test]
    fn apply_batch_repos_and_mcp_conflicts_and_secret_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let existing_repo = dir.path().join("real-repo");
        std::fs::create_dir_all(&existing_repo).unwrap();
        let missing_repo = dir.path().join("missing-repo");

        let (valid, missing) = validate_batch_repositories(&[
            BatchRepoImportItem {
                path: existing_repo.to_string_lossy().into_owned(),
                name: Some("Real".to_owned()),
                group: Some("Core".to_owned()),
                group_id: Some("/w/core".to_owned()),
            },
            BatchRepoImportItem {
                path: missing_repo.to_string_lossy().into_owned(),
                name: Some("Gone".to_owned()),
                group: None,
                group_id: None,
            },
        ]);
        assert_eq!(valid.len(), 1);
        assert_eq!(valid[0].name, "Real");
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].path, missing_repo.to_string_lossy());

        // Seed existing MCP server "waylode"
        let mut store = vec![SavedMcpServerEntry {
            name: "waylode".to_owned(),
            command: "waylode-mcp".to_owned(),
            args: vec!["--stdio".to_owned()],
            source: "cursor".to_owned(),
        }];

        let (imported, skipped, failed) = apply_mcp_imports_in_memory(
            &mut store,
            &[
                // Duplicate defaults to Skip (never overwrites)
                McpImportItem {
                    name: "waylode".to_owned(),
                    target_name: None,
                    command: "other-cmd".to_owned(),
                    args: vec![],
                    source: "codex".to_owned(),
                    on_conflict: McpConflictPolicy::Skip,
                },
                // Duplicate explicitly renamed succeeds
                McpImportItem {
                    name: "waylode".to_owned(),
                    target_name: Some("waylode-codex".to_owned()),
                    command: "waylode-mcp".to_owned(),
                    args: vec!["--read-only".to_owned()],
                    source: "codex".to_owned(),
                    on_conflict: McpConflictPolicy::Rename,
                },
                // Unreviewed raw credential string MUST be refused
                McpImportItem {
                    name: "leaky".to_owned(),
                    target_name: None,
                    command: "node".to_owned(),
                    args: vec![
                        "--api-key".to_owned(),
                        "sk-proj-secret1234567890abcdef".to_owned(),
                    ],
                    source: "codex".to_owned(),
                    on_conflict: McpConflictPolicy::Skip,
                },
                // Redacted entry succeeds
                McpImportItem {
                    name: "clean-fork".to_owned(),
                    target_name: None,
                    command: "clean-mcp".to_owned(),
                    args: vec!["--stdio".to_owned()],
                    source: "fork".to_owned(),
                    on_conflict: McpConflictPolicy::Skip,
                },
            ],
        );

        assert_eq!(imported.len(), 2, "{imported:?}");
        assert_eq!(imported[0].name, "waylode-codex");
        assert_eq!(imported[1].name, "clean-fork");
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].name, "waylode");
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].name, "leaky");
        assert!(failed[0].error.contains("raw credential"));
        // Original "waylode" entry was NOT overwritten
        assert_eq!(store[0].command, "waylode-mcp");
    }

    #[test]
    fn a_database_in_use_says_recent_changes_are_missing() {
        let home = tempfile::tempdir().unwrap();
        let data = home.path().join(".t3").join("userdata");
        std::fs::create_dir_all(&data).unwrap();
        let old = data.join("state.sqlite");
        let write = |file: &Path, folder: &str| {
            let conn = Connection::open(file).unwrap();
            conn.execute(
                "CREATE TABLE projection_projects (title TEXT, workspace_root TEXT)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO projection_projects VALUES ('Project', ?1)",
                [folder],
            )
            .unwrap();
        };
        write(&old, "/code/old");
        let scan = || {
            preview_workspace_imports_with_roots(
                Some(home.path()),
                None,
                ImportSourceFilter::T3Code,
                None,
            )
            .unwrap()
        };
        let found = scan();
        assert!(found.warnings.is_empty(), "{:?}", found.warnings);
        assert_eq!(found.repositories[0].path, "/code/old");

        let new = data.join("statev2.sqlite");
        write(&new, "/code/new");
        std::fs::write(data.join("statev2.sqlite-wal"), b"not empty").unwrap();
        let found = scan();
        assert_eq!(found.repositories.len(), 1, "the newer file replaces it");
        assert_eq!(found.repositories[0].path, "/code/new");
        assert_eq!(found.warnings.len(), 1);
        assert!(found.warnings[0].contains("Recent changes"));
        assert_eq!(found.detected_clients[0].warnings, 1);
    }

    #[test]
    fn a_database_with_too_many_entries_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("many.sqlite");
        {
            let mut conn = Connection::open(&file).unwrap();
            conn.execute("CREATE TABLE projects (path TEXT)", [])
                .unwrap();
            let batch = conn.transaction().unwrap();
            for index in 0..=MAX_IMPORT_DB_ROWS {
                batch
                    .execute(
                        "INSERT INTO projects VALUES (?1)",
                        [format!("/code/{index}")],
                    )
                    .unwrap();
            }
            batch.commit().unwrap();
        }
        let found =
            preview_workspace_imports_with_roots(None, None, ImportSourceFilter::All, Some(&file))
                .unwrap();
        assert_eq!(found.repositories.len(), MAX_IMPORT_DB_ROWS);
        assert_eq!(found.warnings.len(), 1);
        assert!(found.warnings[0].contains("Only the first"));
    }

    #[test]
    fn database_entries_that_cannot_be_read_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("mixed.sqlite");
        {
            let mut conn = Connection::open(&file).unwrap();
            conn.execute_batch(
                "CREATE TABLE projects (path TEXT);
                 INSERT INTO projects VALUES (x'00ff'), ('/code/good');
                 CREATE TABLE mcp_servers (name TEXT, command TEXT, args TEXT);
                 INSERT INTO mcp_servers VALUES ('odd', 'srv', '--port 80');",
            )
            .unwrap();
            let batch = conn.transaction().unwrap();
            for index in 0..MAX_IMPORTED_MCP_SERVERS {
                batch
                    .execute(
                        "INSERT INTO mcp_servers VALUES (?1, 'srv', '[]')",
                        [format!("srv-{index}")],
                    )
                    .unwrap();
            }
            batch.commit().unwrap();
        }
        let found =
            preview_workspace_imports_with_roots(None, None, ImportSourceFilter::All, Some(&file))
                .unwrap();
        assert_eq!(found.repositories.len(), 1);
        assert_eq!(found.repositories[0].path, "/code/good");
        assert_eq!(found.mcp_servers.len(), MAX_IMPORTED_MCP_SERVERS);
        for expected in [
            "1 entries of projects",
            "Only the first 128 entries of mcp_servers",
            "listed without their arguments",
        ] {
            assert!(
                found.warnings.iter().any(|w| w.contains(expected)),
                "{expected}: {:?}",
                found.warnings
            );
        }
        assert_eq!(found.warnings.len(), 3, "{:?}", found.warnings);
    }

    #[test]
    fn a_damaged_table_is_not_taken_for_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("damaged.sqlite");
        {
            let conn = Connection::open(&file).unwrap();
            conn.execute_batch(
                "PRAGMA page_size = 4096;
                 CREATE TABLE projects (path TEXT);
                 INSERT INTO projects VALUES ('/code/one');",
            )
            .unwrap();
        }
        // The first page holds the schema, the rows come after it.
        let mut bytes = std::fs::read(&file).unwrap();
        assert!(bytes.len() > 4096);
        bytes[4096..].fill(0xff);
        std::fs::write(&file, bytes).unwrap();
        let found =
            preview_workspace_imports_with_roots(None, None, ImportSourceFilter::All, Some(&file))
                .unwrap();
        assert!(found.repositories.is_empty());
        assert_eq!(found.warnings.len(), 1, "{:?}", found.warnings);
        assert!(found.warnings[0].contains("Could not read projects"));
    }

    #[test]
    fn a_named_file_gets_its_source_from_its_own_folder_only() {
        let source = |path: &str| infer_custom_source(Path::new(path));
        for unrelated in [
            "/home/me/Code/x/.mcp.json",
            "/home/me/fork/x/.mcp.json",
            "/home/me/fork/.mcp.json",
            "/home/me/tower/github/mcp.json",
            "/home/me/userdata/state.sqlite",
        ] {
            assert_eq!(source(unrelated), None, "{unrelated}");
        }
        assert_eq!(source("/home/me/.cursor/mcp.json"), Some("cursor"));
        assert_eq!(
            source("/home/me/.config/Fork/repositories.json"),
            Some("fork")
        );
        assert_eq!(source("/home/me/.conductor/mcp.json"), Some("conductor"));
        assert_eq!(
            source("/home/me/.t3/userdata/state.sqlite"),
            Some("t3_code")
        );
        assert_eq!(source("/backup/statev2.sqlite"), Some("t3_code"));
    }

    #[test]
    fn a_named_file_of_no_known_tool_is_listed_as_a_custom_file() {
        let dir = tempfile::tempdir().unwrap();
        let scan = |name: &str| {
            let file = dir.path().join(name);
            let found = preview_workspace_imports_with_roots(
                None,
                None,
                ImportSourceFilter::All,
                Some(&file),
            )
            .unwrap();
            let listed: Vec<String> = found.detected_clients.into_iter().map(|c| c.id).collect();
            (found.repositories[0].source.clone(), listed)
        };
        let plist = "<plist><dict><key>path</key><string>/code/one</string></dict></plist>";
        for name in ["other.plist", "other.xml", "bookmarks-v2.plist"] {
            std::fs::write(dir.path().join(name), plist).unwrap();
        }
        let conn = Connection::open(dir.path().join("other.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE projects (path TEXT); INSERT INTO projects VALUES ('/code/one');",
        )
        .unwrap();
        drop(conn);
        std::fs::write(
            dir.path().join("mine.code-workspace"),
            r#"{ "folders": [{ "path": "/code/one" }] }"#,
        )
        .unwrap();
        for (name, source) in [
            ("other.plist", "custom"),
            ("other.xml", "custom"),
            ("other.db", "custom"),
            ("bookmarks-v2.plist", "tower"),
            ("mine.code-workspace", "code_workspace"),
        ] {
            assert_eq!(
                scan(name),
                (source.to_owned(), vec![source.to_owned()]),
                "{name}"
            );
        }
    }

    #[test]
    fn an_escaped_entity_in_a_plist_is_decoded_once() {
        assert_eq!(
            decode_xml_entities("a &amp;lt; b &lt; c &amp; d"),
            "a &lt; b < c & d"
        );
    }

    #[test]
    fn plist_values_the_importer_does_not_use_are_read_past() {
        let root = parse_xml_plist_root(
            "<plist><dict>\
             <key>a</key><integer>7</integer>\
             <key>b</key><integer/>\
             <key>c</key><true/>\
             <key>d</key><false></false>\
             <key>e</key><date>2026-01-01T00:00:00Z</date>\
             <key>name</key><string>App</string>\
             </dict></plist>",
        )
        .unwrap();
        for key in ["a", "b", "c", "d", "e"] {
            assert!(
                matches!(root.dict_get(key), Some(PlistValue::Other)),
                "{key}"
            );
        }
        assert_eq!(
            root.dict_get("name").and_then(PlistValue::as_str),
            Some("App")
        );
    }

    #[test]
    fn a_stored_server_list_that_cannot_be_read_is_not_an_empty_one() {
        let mut cfg = crate::tool_config::ToolConfig::default();
        assert_eq!(saved_mcp_servers_from_config(&cfg), Ok(Vec::new()));
        cfg.unknown.insert(
            IMPORTED_MCP_SERVERS_KEY.to_owned(),
            serde_json::json!([{ "name": "kept", "command": 7 }]),
        );
        let saved = saved_mcp_servers_from_config(&cfg);
        assert!(saved.is_err(), "{saved:?}");

        let mut preview = Accumulator::default().finish();
        add_existing_mcp_names(&mut preview, saved);
        assert!(preview.existing_mcp_names.is_empty());
        assert_eq!(preview.warnings.len(), 1);
        assert!(preview.warnings[0].contains(IMPORTED_MCP_SERVERS_KEY));
    }

    #[test]
    fn the_name_and_source_of_a_server_are_checked_before_storing() {
        const TOKEN: &str = "sk-proj-abcdefghijklmnopqrstuvwxyz123456";
        let item = |name: &str, target: Option<&str>, source: &str| McpImportItem {
            name: name.to_owned(),
            target_name: target.map(str::to_owned),
            command: "srv".to_owned(),
            args: vec![],
            source: source.to_owned(),
            on_conflict: McpConflictPolicy::Skip,
        };
        let long = "s".repeat(MAX_MCP_NAME_BYTES + 1);
        for bad in [
            item(TOKEN, None, "codex"),
            item("srv", Some(TOKEN), "codex"),
            item("srv", None, TOKEN),
            item("srv", None, "co\ndex"),
            item("srv", None, &long),
            item("srv", None, " "),
        ] {
            let mut store = Vec::new();
            let (imported, _, failed) =
                apply_mcp_imports_in_memory(&mut store, std::slice::from_ref(&bad));
            assert!(imported.is_empty() && store.is_empty(), "{bad:?}");
            assert_eq!(failed.len(), 1, "{bad:?}");
            assert!(!format!("{failed:?}").contains(TOKEN), "{failed:?}");
        }
        let mut store = Vec::new();
        apply_mcp_imports_in_memory(&mut store, &[item("github-token", None, "claude_code")]);
        assert_eq!(store.len(), 1);
    }

    /// None of these values has a prefix that gives it away.
    #[test]
    fn a_secret_in_the_argument_after_its_flag_is_masked_and_refused() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".codex")).unwrap();
        std::fs::write(
            home.path().join(".codex/config.toml"),
            "[mcp_servers.toml]\ncommand = \"srv\"\nargs = [\"--token\", \"hunter2hunter2\"]\n",
        )
        .unwrap();
        let args = |list: &[&str]| list.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
        let cases = [
            args(&["--token", "hunter2hunter2"]),
            args(&["serve", "--api-key", "hunter2hunter2", "--stdio"]),
            args(&["--github-token", "hunter2hunter2"]),
            args(&["--key", "hunter2hunter2"]),
            args(&["--key=hunter2hunter2"]),
            args(&["-u", "me:hunter2hunter2"]),
        ];
        let servers: serde_json::Map<String, Value> = cases
            .iter()
            .enumerate()
            .map(|(index, args)| {
                (
                    format!("json-{index}"),
                    serde_json::json!({ "command": "srv", "args": args }),
                )
            })
            .collect();
        std::fs::write(
            home.path().join(".claude.json"),
            serde_json::json!({ "mcpServers": servers }).to_string(),
        )
        .unwrap();

        let found = preview_workspace_imports_with_roots(
            Some(home.path()),
            None,
            ImportSourceFilter::All,
            None,
        )
        .unwrap();
        assert_eq!(found.mcp_servers.len(), cases.len() + 1);
        assert!(!serde_json::to_string(&found).unwrap().contains("hunter2"));
        assert!(
            found.mcp_servers.iter().all(|m| m.redacted),
            "{:?}",
            found.mcp_servers
        );

        let item = |args: Vec<String>| McpImportItem {
            name: "srv".to_owned(),
            target_name: None,
            command: "srv".to_owned(),
            args,
            source: "codex".to_owned(),
            on_conflict: McpConflictPolicy::Skip,
        };
        for args in cases {
            let mut store = Vec::new();
            let (_, _, failed) = apply_mcp_imports_in_memory(&mut store, &[item(args.clone())]);
            assert_eq!(failed.len(), 1, "{args:?}");
            assert!(store.is_empty(), "{args:?}");
        }
        // What the preview masked can be stored, and plain arguments are untouched.
        for args in [
            args(&["--token", "<redacted>"]),
            args(&["mcp", "--stdio", "--port", "8080", "--public-key", "a.pem"]),
        ] {
            let mut store = Vec::new();
            apply_mcp_imports_in_memory(&mut store, &[item(args.clone())]);
            assert_eq!(store.len(), 1, "{args:?}");
            assert_eq!(store[0].args, args);
        }
    }
}
