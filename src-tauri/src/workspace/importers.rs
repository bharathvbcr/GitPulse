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
const MAX_MCP_ARGS: usize = 64;
const MAX_MCP_ARG_BYTES: usize = 2048;
const MAX_IMPORTED_SETTINGS: usize = 64;
const MAX_IMPORTED_SESSIONS: usize = 128;
const MAX_SESSION_MESSAGES: usize = 200;
const MAX_SESSION_BODY_BYTES: usize = 64 * 1024;
const MAX_SESSION_EXCERPT_CHARS: usize = 240;
const MAX_SESSION_TITLE_CHARS: usize = 120;

/// Top-level key under Waylode's `tools.json` (`ToolConfig::unknown`) storing
/// user-approved MCP server definitions imported via the migration wizard.
pub const IMPORTED_MCP_SERVERS_KEY: &str = "imported_mcp_servers";

/// Top-level key under Waylode's `tools.json` (`ToolConfig::unknown`) storing
/// validated portable non-security preferences imported via the migration wizard.
pub const IMPORTED_PORTABLE_SETTINGS_KEY: &str = "imported_portable_settings";

/// Subdirectory under Waylode's state dir storing read-only archived sessions.
const IMPORTED_SESSIONS_DIR_NAME: &str = "imported-mavi-sessions";

/// Strictly allowlisted portable preference keys that the migration wizard may
/// extract and import. Security locks, trust grants, command gates, protection
/// modes, and secret stores are never in this list.
pub const PORTABLE_SETTING_KEYS: &[&str] = &[
    "theme",
    "terminalFontSize",
    "tabWidth",
    "diffWordWrap",
    "diffLayout",
    "sidebarSide",
    "fontMono",
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedClientSummary {
    pub id: String,
    pub label: String,
    pub detected: bool,
    pub repositories: usize,
    pub mcp_servers: usize,
    pub warnings: usize,
    #[serde(default)]
    pub settings: usize,
    #[serde(default)]
    pub sessions: usize,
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
    #[serde(default)]
    pub settings: Vec<ImportedSettingEntry>,
    #[serde(default)]
    pub sessions: Vec<ImportedSessionEntry>,
}

/// One portable, non-security preference mapped from an external client config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedSettingEntry {
    pub source: String,
    pub source_key: String,
    pub target_key: String,
    pub label: String,
    pub value: Value,
    #[serde(default)]
    pub source_file: Option<String>,
}

/// One redacted, read-only session record discovered in an external client store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedSessionEntry {
    pub id: String,
    pub source: String,
    pub title: String,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub updated_at_ms: u64,
    #[serde(default)]
    pub turn_count: u32,
    #[serde(default)]
    pub preview_excerpt: String,
    #[serde(default)]
    pub transcript_body: String,
    #[serde(default)]
    pub redacted: bool,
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
    Orca,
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
            "orca" | "orca-git" | "orca_git" => Ok(Self::Orca),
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
                | Self::Orca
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
    /// Not taken from the request: an imported server is stored disabled.
    #[serde(default)]
    pub enabled: bool,
}

/// One user-selected portable setting to apply during workspace migration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingImportItem {
    pub source: String,
    pub source_key: String,
    pub target_key: String,
    pub value: Value,
}

/// One user-selected external session to import as a read-only archive in Mavi.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionImportItem {
    pub id: String,
    pub source: String,
    pub title: String,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub updated_at_ms: u64,
    #[serde(default)]
    pub turn_count: u32,
    #[serde(default)]
    pub preview_excerpt: String,
    #[serde(default)]
    pub transcript_body: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceImportApplyRequest {
    #[serde(default)]
    pub repositories: Vec<BatchRepoImportItem>,
    #[serde(default)]
    pub mcp_servers: Vec<McpImportItem>,
    #[serde(default)]
    pub settings: Vec<SettingImportItem>,
    #[serde(default)]
    pub sessions: Vec<SessionImportItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedMcpServerEntry {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub source: String,
    /// Opt-in runtime activation flag for Mavi; defaults to `false`.
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSettingImport {
    pub target_key: String,
    pub source: String,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedSettingImport {
    pub target_key: String,
    pub source: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedSettingImport {
    pub target_key: String,
    pub source: String,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSessionImport {
    pub id: String,
    pub source: String,
    pub title: String,
    pub archive_path: String,
    #[serde(default)]
    pub redacted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedSessionImport {
    pub id: String,
    pub source: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedSessionImport {
    pub id: String,
    pub source: String,
    pub error: String,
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
    #[serde(default)]
    pub imported_settings: Vec<SavedSettingImport>,
    #[serde(default)]
    pub skipped_settings: Vec<SkippedSettingImport>,
    #[serde(default)]
    pub failed_settings: Vec<FailedSettingImport>,
    #[serde(default)]
    pub imported_sessions: Vec<SavedSessionImport>,
    #[serde(default)]
    pub skipped_sessions: Vec<SkippedSessionImport>,
    #[serde(default)]
    pub failed_sessions: Vec<FailedSessionImport>,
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
/// redacted MCP server definitions into Waylode's own `tools.json` after
/// explicit native OS confirmation.
///
/// Never modifies any external client file and never executes imported MCP commands.
#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_workspace_import_apply(
    request: WorkspaceImportApplyRequest,
) -> Result<WorkspaceImportApplyReceipt, IpcError> {
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_workspace_import_apply"), move || {
            #[cfg(feature = "gui")]
            let confirm = &crate::desktop::confirm::native;
            #[cfg(not(feature = "gui"))]
            let confirm = &|_: &str, _: &str| false;
            apply_workspace_import_confirmed(request, confirm)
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

/// Returns only opted-in (`enabled == true`) imported MCP servers whose command
/// and arguments contain no unredacted secrets.
pub fn active_imported_mcp_servers() -> Vec<SavedMcpServerEntry> {
    let Ok(saved) = saved_mcp_servers() else {
        return Vec::new();
    };
    saved
        .into_iter()
        .filter(|entry| {
            entry.enabled
                && !entry.command.trim().is_empty()
                && !contains_unredacted_secret(&entry.command)
                && !entry.args.iter().any(|arg| contains_unredacted_secret(arg))
                && redact_mcp_args(&entry.args) == entry.args
        })
        .collect()
}

/// Updates the opt-in activation state of one saved imported MCP server in
/// Waylode's `tools.json`. Refuses to enable an entry that contains an
/// unredacted credential.
pub fn set_saved_mcp_server_enabled(
    name: &str,
    enabled: bool,
) -> Result<Vec<SavedMcpServerEntry>, String> {
    let needle = name.trim();
    if needle.is_empty() {
        return Err("MCP server name cannot be empty.".to_owned());
    }
    crate::tool_config::update(|cfg| {
        let mut existing = saved_mcp_servers_from_config(cfg)?;
        let Some(entry) = existing
            .iter_mut()
            .find(|item| item.name.eq_ignore_ascii_case(needle))
        else {
            return Err(format!(
                "No imported MCP server named '{needle}' is stored in tools.json."
            ));
        };
        if enabled
            && (contains_unredacted_secret(&entry.command)
                || entry.args.iter().any(|arg| contains_unredacted_secret(arg))
                || redact_mcp_args(&entry.args) != entry.args)
        {
            return Err(format!(
                "Refused to enable imported MCP server '{needle}': it contains an unredacted credential."
            ));
        }
        entry.enabled = enabled;
        let val = serde_json::to_value(&existing)
            .map_err(|e| format!("failed to serialize imported MCP servers: {e}"))?;
        cfg.unknown.insert(IMPORTED_MCP_SERVERS_KEY.to_owned(), val);
        Ok(existing)
    })
}

/// Reads previously imported portable non-security settings from `tools.json`.
pub fn saved_portable_settings() -> Result<BTreeMap<String, Value>, String> {
    let cfg = crate::tool_config::load()?;
    saved_portable_settings_from_config(&cfg)
}

fn saved_portable_settings_from_config(
    cfg: &crate::tool_config::ToolConfig,
) -> Result<BTreeMap<String, Value>, String> {
    let Some(raw) = cfg.unknown.get(IMPORTED_PORTABLE_SETTINGS_KEY) else {
        return Ok(BTreeMap::new());
    };
    serde_json::from_value::<BTreeMap<String, Value>>(raw.clone())
        .map_err(|e| format!("The portable settings stored in tools.json could not be read: {e}"))
}

/// Returns true iff `target_key` is in the strict portable non-security allowlist.
pub fn is_portable_setting_key(target_key: &str) -> bool {
    PORTABLE_SETTING_KEYS.contains(&target_key)
}

/// Validates and normalizes one portable setting value. Any non-allowlisted key
/// (such as security locks, protection modes, trust grants, or credentials) is
/// refused.
pub fn validate_portable_setting(target_key: &str, value: &Value) -> Result<Value, String> {
    if !is_portable_setting_key(target_key) {
        return Err(format!(
            "Setting '{target_key}' is not a portable non-security preference and cannot be imported."
        ));
    }
    match target_key {
        "theme" => {
            let s = value
                .as_str()
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .ok_or_else(|| "Theme must be a string (light, dark, or system).".to_owned())?;
            match s.as_str() {
                "light" | "dark" | "system" => Ok(Value::String(s)),
                _ => Err(format!("Unsupported theme value '{s}'.")),
            }
        }
        "terminalFontSize" => {
            let n = value
                .as_i64()
                .or_else(|| value.as_f64().map(|f| f.round() as i64))
                .ok_or_else(|| "Terminal font size must be a number.".to_owned())?;
            if !(10..=24).contains(&n) {
                return Err("Terminal font size must be between 10 and 24.".to_owned());
            }
            Ok(Value::Number(serde_json::Number::from(n)))
        }
        "tabWidth" => {
            let n = value
                .as_i64()
                .ok_or_else(|| "Tab width must be an integer (2, 4, or 8).".to_owned())?;
            match n {
                2 | 4 | 8 => Ok(Value::Number(serde_json::Number::from(n))),
                _ => Err(format!("Tab width must be 2, 4, or 8 (got {n}).")),
            }
        }
        "diffWordWrap" => {
            let b = value
                .as_bool()
                .ok_or_else(|| "Diff word wrap must be a boolean.".to_owned())?;
            Ok(Value::Bool(b))
        }
        "diffLayout" => {
            let s = value
                .as_str()
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .ok_or_else(|| "Diff layout must be 'split' or 'unified'.".to_owned())?;
            match s.as_str() {
                "split" | "unified" => Ok(Value::String(s)),
                _ => Err(format!("Unsupported diff layout '{s}'.")),
            }
        }
        "sidebarSide" => {
            let s = value
                .as_str()
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .ok_or_else(|| "Sidebar side must be 'left' or 'right'.".to_owned())?;
            match s.as_str() {
                "left" | "right" => Ok(Value::String(s)),
                _ => Err(format!("Unsupported sidebar side '{s}'.")),
            }
        }
        "fontMono" => {
            let s = value
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Monospace font family must be a non-empty string.".to_owned())?;
            if s.len() > 120 || s.chars().any(|c| c.is_control()) {
                return Err(
                    "Monospace font family is too long or contains control characters.".to_owned(),
                );
            }
            if contains_unredacted_secret(s) {
                return Err(
                    "Refused to import a setting value that looks like a secret.".to_owned(),
                );
            }
            Ok(Value::String(s.to_owned()))
        }
        _ => Err(format!("Setting '{target_key}' is not allowed.")),
    }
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

fn format_mcp_entry_for_prompt(entry: &SavedMcpServerEntry) -> String {
    let quoted = crate::tool_config::format_launcher_arg_for_prompt;
    let mut line = format!(
        "{} (from {}): {}",
        quoted(&entry.name),
        quoted(&entry.source),
        quoted(&entry.command)
    );
    if !entry.args.is_empty() {
        let escaped_args: Vec<String> = entry.args.iter().map(|arg| quoted(arg)).collect();
        line.push_str(&format!(" [{}]", escaped_args.join(", ")));
    }
    line
}

type McpImportOutcome = (
    Vec<SavedMcpServerEntry>,
    Vec<SkippedMcpImport>,
    Vec<FailedMcpImport>,
);

/// Stores `items` once `confirm` has shown the person what would be stored. It
/// asks nothing when nothing would be.
fn apply_mcp_imports_confirmed(
    items: &[McpImportItem],
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<McpImportOutcome, String> {
    // Fail closed if tools.json or its existing imported_mcp_servers block is unreadable.
    let current = crate::tool_config::load()?;
    let mut preview_existing = saved_mcp_servers_from_config(&current)?;
    let preview = apply_mcp_imports_in_memory(&mut preview_existing, items);
    if preview.0.is_empty() {
        return Ok(preview);
    }
    let approved = preview.0;
    let lines: Vec<String> = approved.iter().map(format_mcp_entry_for_prompt).collect();
    let message = format!(
        "Waylode will save these imported MCP server definitions to tools.json:\n\n{}\n\nOnly continue if you trust these commands.",
        lines.join("\n")
    );
    if !confirm("Import MCP server definitions?", &message) {
        return Err("MCP server import was cancelled: the change was not confirmed.".to_owned());
    }
    crate::tool_config::update(|cfg| {
        let mut existing = saved_mcp_servers_from_config(cfg)?;
        let outcome = apply_mcp_imports_in_memory(&mut existing, items);
        if outcome.0.iter().any(|entry| !approved.contains(entry)) {
            return Err(
                "MCP server import was not saved: tools.json changed concurrently; please retry."
                    .to_owned(),
            );
        }
        if !outcome.0.is_empty() {
            let val = serde_json::to_value(&existing)
                .map_err(|e| format!("failed to serialize imported MCP servers: {e}"))?;
            cfg.unknown.insert(IMPORTED_MCP_SERVERS_KEY.to_owned(), val);
        }
        Ok(outcome)
    })
}

/// Validates selected repositories and persists selected MCP servers,
/// portable non-security settings, and read-only session archives.
///
/// MCP servers are stored only after `confirm` (the system's own dialog in the
/// app) said yes to them. When it says no, or `tools.json` is unreadable,
/// nothing of the request is written.
pub fn apply_workspace_import_confirmed(
    request: WorkspaceImportApplyRequest,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<WorkspaceImportApplyReceipt, CommandError> {
    let (validated_repositories, missing_repositories) =
        validate_batch_repositories(&request.repositories);
    let mut receipt = WorkspaceImportApplyReceipt {
        validated_repositories,
        missing_repositories,
        ..Default::default()
    };
    if !request.mcp_servers.is_empty() {
        let (imported, skipped, failed) =
            apply_mcp_imports_confirmed(&request.mcp_servers, confirm)
                .map_err(CommandError::plain)?;
        receipt.imported_mcp_servers = imported;
        receipt.skipped_mcp_servers = skipped;
        receipt.failed_mcp_servers = failed;
    }
    if !request.settings.is_empty() {
        let settings_outcome = crate::tool_config::update(|cfg| {
            let mut existing = saved_portable_settings_from_config(cfg)?;
            let outcome = apply_settings_imports_in_memory(&mut existing, &request.settings);
            if !outcome.0.is_empty() {
                let val = serde_json::to_value(&existing)
                    .map_err(|e| format!("failed to serialize imported portable settings: {e}"))?;
                cfg.unknown
                    .insert(IMPORTED_PORTABLE_SETTINGS_KEY.to_owned(), val);
            }
            Ok(outcome)
        })
        .map_err(CommandError::plain)?;
        receipt.imported_settings = settings_outcome.0;
        receipt.skipped_settings = settings_outcome.1;
        receipt.failed_settings = settings_outcome.2;
    }
    if !request.sessions.is_empty() {
        let (imported, skipped, failed) = apply_session_imports(&request.sessions);
        receipt.imported_sessions = imported;
        receipt.skipped_sessions = skipped;
        receipt.failed_sessions = failed;
    }
    Ok(receipt)
}

/// [`apply_workspace_import_confirmed`] with every MCP server already agreed to,
/// for a caller that is the person. The app's command never takes this path.
pub fn apply_workspace_import(
    request: WorkspaceImportApplyRequest,
) -> Result<WorkspaceImportApplyReceipt, CommandError> {
    apply_workspace_import_confirmed(request, &|_, _| true)
}

fn apply_settings_imports_in_memory(
    existing: &mut BTreeMap<String, Value>,
    items: &[SettingImportItem],
) -> (
    Vec<SavedSettingImport>,
    Vec<SkippedSettingImport>,
    Vec<FailedSettingImport>,
) {
    let mut imported = Vec::new();
    let mut skipped = Vec::new();
    let mut failed = Vec::new();
    let mut seen_keys = BTreeSet::new();

    for item in items.iter().take(MAX_IMPORTED_SETTINGS) {
        let target_key = item.target_key.trim().to_owned();
        let source = item.source.trim().to_owned();
        if target_key.is_empty() || source.is_empty() {
            failed.push(FailedSettingImport {
                target_key,
                source,
                error: "Setting target key and source cannot be empty.".to_owned(),
            });
            continue;
        }
        if !seen_keys.insert(target_key.clone()) {
            skipped.push(SkippedSettingImport {
                target_key,
                source,
                reason: "Duplicate setting in import batch.".to_owned(),
            });
            continue;
        }
        match validate_portable_setting(&target_key, &item.value) {
            Ok(clean_val) => {
                if existing.get(&target_key) == Some(&clean_val) {
                    skipped.push(SkippedSettingImport {
                        target_key,
                        source,
                        reason: "Setting already has this value in Waylode.".to_owned(),
                    });
                    continue;
                }
                existing.insert(target_key.clone(), clean_val.clone());
                imported.push(SavedSettingImport {
                    target_key,
                    source,
                    value: clean_val,
                });
            }
            Err(err) => {
                failed.push(FailedSettingImport {
                    target_key,
                    source,
                    error: err,
                });
            }
        }
    }
    (imported, skipped, failed)
}

/// Returns the private archive directory and Mavi transcript index path for
/// imported read-only sessions. Respects `WAYLODE_TOOL_CONFIG` /
/// `GITPULSE_TOOL_CONFIG` so tests remain hermetic.
pub fn imported_sessions_storage_paths() -> Result<(PathBuf, PathBuf), String> {
    #[cfg(feature = "gui")]
    let index_file = crate::mavi::transcript_index::INDEX_FILE;
    #[cfg(not(feature = "gui"))]
    let index_file = "mavi-transcript-index.sqlite";

    if let Some(cfg_override) = std::env::var_os(crate::tool_config::TOOL_CONFIG_ENV)
        .or_else(|| std::env::var_os(crate::tool_config::LEGACY_TOOL_CONFIG_ENV))
        .filter(|v| !v.is_empty())
    {
        let base = PathBuf::from(cfg_override)
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| "Could not determine parent directory of tool config.".to_owned())?;
        return Ok((base.join(IMPORTED_SESSIONS_DIR_NAME), base.join(index_file)));
    }
    let state = crate::path_layout::state_dir()
        .ok_or_else(|| "Could not determine Waylode's state folder.".to_owned())?;
    Ok((
        state.join(IMPORTED_SESSIONS_DIR_NAME),
        state.join(index_file),
    ))
}

#[cfg(not(feature = "gui"))]
fn upsert_imported_archive_fallback(
    db_path: &Path,
    source_uri: &str,
    resume_id: &str,
    repo_root: Option<&str>,
    title: &str,
    body: &str,
    updated_at_ms: u64,
    turn_count: u32,
) -> Result<(), String> {
    if let Some(parent) = db_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let conn = rusqlite::Connection::open(db_path).map_err(|e| e.to_string())?;
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS mavi_indexed_files (
            source_path     TEXT PRIMARY KEY,
            backend         TEXT NOT NULL,
            resume_id       TEXT NOT NULL,
            repo_root       TEXT,
            title           TEXT NOT NULL,
            model           TEXT,
            turn_count      INTEGER NOT NULL DEFAULT 0,
            updated_at_ms   INTEGER NOT NULL,
            file_mtime_ms   INTEGER NOT NULL,
            file_size       INTEGER NOT NULL,
            body_bytes      INTEGER NOT NULL DEFAULT 0,
            state           TEXT NOT NULL DEFAULT 'indexed'
        );
        CREATE VIRTUAL TABLE IF NOT EXISTS mavi_transcript_fts USING fts5(
            source_path UNINDEXED,
            backend UNINDEXED,
            resume_id UNINDEXED,
            repo_root UNINDEXED,
            title,
            body,
            tokenize='unicode61'
        );
        "#,
    )
    .map_err(|e| e.to_string())?;

    let already_exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM mavi_indexed_files WHERE source_path = ?1)",
            rusqlite::params![source_uri],
            |row| row.get(0),
        )
        .unwrap_or(false);
    if already_exists {
        return Ok(());
    }

    conn.execute(
        "INSERT OR REPLACE INTO mavi_indexed_files \
         (source_path, backend, resume_id, repo_root, title, model, turn_count, updated_at_ms, file_mtime_ms, file_size, body_bytes, state) \
         VALUES (?1, 'imported', ?2, ?3, ?4, NULL, ?5, ?6, ?6, ?7, ?7, 'indexed')",
        rusqlite::params![
            source_uri,
            resume_id,
            repo_root,
            title,
            turn_count as i64,
            updated_at_ms as i64,
            body.len() as i64,
        ],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO mavi_transcript_fts (source_path, backend, resume_id, repo_root, title, body) \
         VALUES (?1, 'imported', ?2, ?3, ?4, ?5)",
        rusqlite::params![source_uri, resume_id, repo_root, title, body],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ArchivedImportedSession {
    schema: &'static str,
    read_only: bool,
    resumable: bool,
    id: String,
    source: String,
    title: String,
    repo_path: Option<String>,
    updated_at_ms: u64,
    turn_count: u32,
    preview_excerpt: String,
    transcript_body: String,
    redacted: bool,
}

fn sanitize_archive_slug(raw: &str) -> String {
    let mut slug: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    if slug.is_empty() {
        slug.push_str("session");
    }
    slug
}

fn apply_session_imports(
    items: &[SessionImportItem],
) -> (
    Vec<SavedSessionImport>,
    Vec<SkippedSessionImport>,
    Vec<FailedSessionImport>,
) {
    let mut imported = Vec::new();
    let mut skipped = Vec::new();
    let mut failed = Vec::new();

    let (archive_dir, index_db) = match imported_sessions_storage_paths() {
        Ok(paths) => paths,
        Err(err) => {
            for item in items.iter().take(MAX_IMPORTED_SESSIONS) {
                failed.push(FailedSessionImport {
                    id: item.id.clone(),
                    source: item.source.clone(),
                    error: err.clone(),
                });
            }
            return (imported, skipped, failed);
        }
    };

    if let Err(err) = std::fs::create_dir_all(&archive_dir) {
        for item in items.iter().take(MAX_IMPORTED_SESSIONS) {
            failed.push(FailedSessionImport {
                id: item.id.clone(),
                source: item.source.clone(),
                error: format!("Could not create archive folder: {err}"),
            });
        }
        return (imported, skipped, failed);
    }

    // The person's choice holds here too: with the conversation index off,
    // no conversation text goes into it.
    let indexing = crate::tool_config::mavi_conversation_index();
    #[cfg(feature = "gui")]
    let mut index = indexing
        .then(|| crate::mavi::transcript_index::TranscriptIndex::open(&index_db).ok())
        .flatten();
    let mut seen = BTreeSet::new();

    for item in items.iter().take(MAX_IMPORTED_SESSIONS) {
        let id = item.id.trim().to_owned();
        let source = item.source.trim().to_owned();
        if id.is_empty() || source.is_empty() {
            failed.push(FailedSessionImport {
                id,
                source,
                error: "Session id and source cannot be empty.".to_owned(),
            });
            continue;
        }
        if !seen.insert((source.clone(), id.clone())) {
            skipped.push(SkippedSessionImport {
                id,
                source,
                reason: "Duplicate session in import batch.".to_owned(),
            });
            continue;
        }

        // Defense-in-depth: redact every text field again before storage.
        let clean_title_raw = crate::ledger::redact::full_text(item.title.trim());
        let clean_title: String = clean_title_raw
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_SESSION_TITLE_CHARS)
            .collect();
        let clean_excerpt_raw = crate::ledger::redact::full_text(item.preview_excerpt.trim());
        let clean_excerpt: String = clean_excerpt_raw
            .chars()
            .take(MAX_SESSION_EXCERPT_CHARS)
            .collect();
        let clean_body_full = crate::ledger::redact::full_text(&item.transcript_body);
        let mut body_end = clean_body_full.len().min(MAX_SESSION_BODY_BYTES);
        while body_end > 0 && !clean_body_full.is_char_boundary(body_end) {
            body_end -= 1;
        }
        let clean_body = clean_body_full[..body_end].to_owned();
        let redacted = clean_title != item.title.trim()
            || clean_excerpt != item.preview_excerpt.trim()
            || clean_body_full != item.transcript_body;

        if contains_unredacted_secret(&clean_title)
            || contains_unredacted_secret(&clean_excerpt)
            || contains_unredacted_secret(&clean_body)
        {
            failed.push(FailedSessionImport {
                id,
                source,
                error:
                    "Refused to archive session: secret redaction check did not clear all tokens."
                        .to_owned(),
            });
            continue;
        }

        let filename = format!(
            "{}-{}.json",
            sanitize_archive_slug(&source),
            sanitize_archive_slug(&id)
        );
        let archive_path = archive_dir.join(&filename);
        if archive_path.exists() {
            skipped.push(SkippedSessionImport {
                id,
                source,
                reason: "This session is already archived in Mavi.".to_owned(),
            });
            continue;
        }

        let display_title = if clean_title.is_empty() {
            format!("Imported {source} session")
        } else {
            clean_title
        };
        let record = ArchivedImportedSession {
            schema: "waylode-imported-session/1",
            read_only: true,
            resumable: false,
            id: id.clone(),
            source: source.clone(),
            title: display_title.clone(),
            repo_path: item
                .repo_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            updated_at_ms: item.updated_at_ms,
            turn_count: item.turn_count,
            preview_excerpt: clean_excerpt,
            transcript_body: clean_body.clone(),
            redacted,
        };

        let serialized = match serde_json::to_string_pretty(&record) {
            Ok(s) => s,
            Err(e) => {
                failed.push(FailedSessionImport {
                    id,
                    source,
                    error: format!("Could not serialize archived session: {e}"),
                });
                continue;
            }
        };
        if let Err(e) = crate::runner::provision::write_private_file_atomic(
            &archive_path,
            serialized.as_bytes(),
            "Archived session",
        ) {
            failed.push(FailedSessionImport {
                id,
                source,
                error: format!("Could not write archived session: {e}"),
            });
            continue;
        }

        let source_uri = format!("imported://{source}/{id}");
        let index_body = if clean_body.is_empty() {
            record.preview_excerpt.as_str()
        } else {
            clean_body.as_str()
        };
        #[cfg(feature = "gui")]
        if let Some(ref mut idx) = index {
            let _ = idx.upsert_imported_archive(
                &source_uri,
                &id,
                record.repo_path.as_deref(),
                &display_title,
                index_body,
                record.updated_at_ms,
                record.turn_count,
                None,
            );
        }
        #[cfg(not(feature = "gui"))]
        if indexing {
            let _ = upsert_imported_archive_fallback(
                &index_db,
                &source_uri,
                &id,
                record.repo_path.as_deref(),
                &display_title,
                index_body,
                record.updated_at_ms,
                record.turn_count,
            );
        }

        imported.push(SavedSessionImport {
            id,
            source,
            title: display_title,
            archive_path: archive_path.display().to_string(),
            redacted,
        });
    }

    (imported, skipped, failed)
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

/// Checks what starts a server before it is stored: the URL of a remote one, or
/// the program of a local one. Both are handed on as one JSON string and never
/// to a shell, so a URL keeps its query and an absolute path its spaces.
fn validate_mcp_command(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        if trimmed.len() > MAX_MCP_ARG_BYTES {
            return Err(format!("MCP server URL exceeds {MAX_MCP_ARG_BYTES} bytes."));
        }
        if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err("MCP server URL cannot contain whitespace or control characters.".into());
        }
        return match url::Url::parse(trimmed) {
            Ok(url) if url.has_host() => Ok(trimmed.to_owned()),
            _ => Err("MCP server URL is not a valid http or https address.".into()),
        };
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return crate::tool_config::validate_custom_launcher_binary(trimmed)
            .map_err(|err| err.replace("Custom launcher binary", "MCP server command"));
    }
    if trimmed.len() > MAX_MCP_ARG_BYTES {
        return Err(format!(
            "MCP server command exceeds {MAX_MCP_ARG_BYTES} bytes."
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("MCP server command cannot contain control characters.".into());
    }
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("MCP server command cannot contain '..' path traversal components.".into());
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
        let command = match validate_mcp_command(&item.command) {
            Ok(valid) => valid,
            Err(err) => {
                failed.push(FailedMcpImport {
                    name: base_name,
                    source,
                    error: err,
                });
                continue;
            }
        };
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
        if contains_unredacted_secret(&command)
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
            command,
            args: item.args.clone(),
            source,
            // Turned on by the person in Mavi, never by the import.
            enabled: false,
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
        scan_claude_code_sessions(home, &mut acc);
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

    if filter.includes(ImportSourceFilter::Orca) {
        acc.looked_for.insert("orca");
        scan_orca(home, appdata, &mut acc);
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
    ("orca", "Orca"),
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
    seen_settings: BTreeSet<(String, String)>,
    settings: Vec<ImportedSettingEntry>,
    seen_sessions: BTreeSet<(String, String)>,
    sessions: Vec<ImportedSessionEntry>,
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

    fn push_setting(
        &mut self,
        source: &str,
        source_key: &str,
        target_key: &str,
        label: &str,
        value: Value,
        source_file: Option<&Path>,
    ) {
        if self.settings.len() >= MAX_IMPORTED_SETTINGS {
            return;
        }
        let Ok(clean_val) = validate_portable_setting(target_key, &value) else {
            return;
        };
        self.record_detected(source);
        if self
            .seen_settings
            .insert((source.to_owned(), target_key.to_owned()))
        {
            self.settings.push(ImportedSettingEntry {
                source: source.to_owned(),
                source_key: source_key.to_owned(),
                target_key: target_key.to_owned(),
                label: label.to_owned(),
                value: clean_val,
                source_file: source_file.map(|p| p.display().to_string()),
            });
        }
    }

    fn push_session(&mut self, entry: ImportedSessionEntry) {
        if self.sessions.len() >= MAX_IMPORTED_SESSIONS
            || entry.id.trim().is_empty()
            || entry.source.trim().is_empty()
        {
            return;
        }
        self.record_detected(&entry.source);
        if self
            .seen_sessions
            .insert((entry.source.clone(), entry.id.clone()))
        {
            self.sessions.push(entry);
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
        let mut settings = self.settings;
        settings.sort_by(|a, b| {
            a.source
                .cmp(&b.source)
                .then_with(|| a.target_key.cmp(&b.target_key))
        });
        let mut sessions = self.sessions;
        sessions.sort_by(|a, b| {
            b.updated_at_ms
                .cmp(&a.updated_at_ms)
                .then_with(|| a.source.cmp(&b.source))
                .then_with(|| a.id.cmp(&b.id))
        });

        let mut repo_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for r in &repositories {
            *repo_counts.entry(r.source.as_str()).or_insert(0) += 1;
        }
        let mut mcp_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for m in &mcp_servers {
            *mcp_counts.entry(m.source.as_str()).or_insert(0) += 1;
        }
        let mut setting_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for s in &settings {
            *setting_counts.entry(s.source.as_str()).or_insert(0) += 1;
        }
        let mut session_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for s in &sessions {
            *session_counts.entry(s.source.as_str()).or_insert(0) += 1;
        }
        let detected_clients = ALL_CLIENT_SPECS
            .iter()
            .map(|(id, label)| {
                let repos = repo_counts.get(id).copied().unwrap_or(0);
                let mcps = mcp_counts.get(id).copied().unwrap_or(0);
                let warns = self.source_warnings.get(*id).copied().unwrap_or(0);
                let sets = setting_counts.get(id).copied().unwrap_or(0);
                let sess = session_counts.get(id).copied().unwrap_or(0);
                let detected = self.detected_sources.contains(*id)
                    || repos > 0
                    || mcps > 0
                    || warns > 0
                    || sets > 0
                    || sess > 0;
                DetectedClientSummary {
                    id: (*id).to_owned(),
                    label: (*label).to_owned(),
                    detected,
                    repositories: repos,
                    mcp_servers: mcps,
                    warnings: warns,
                    settings: sets,
                    sessions: sess,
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
            settings,
            sessions,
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
        ("com.orca.app" | ".orca" | "orca", _) | (_, "orca.db") => Some("orca"),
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

    let settings_json = user_dir.join("settings.json");
    if settings_json.is_file() {
        acc.record_source(&settings_json);
        match read_bounded(&settings_json).and_then(|t| {
            serde_json::from_str::<Value>(&strip_jsonc(&t)).map_err(|e| e.to_string())
        }) {
            Ok(val) => extract_vscode_portable_settings(&val, source, &settings_json, acc),
            Err(err) => acc.push_warning_for(
                source,
                format!("Could not parse {}: {err}", settings_json.display()),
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

/// Reads the projects and archived threads T3 Code lists in
/// `~/.t3/userdata/statev2.sqlite` (and legacy `state.sqlite`) strictly
/// read-only (`immutable=1`), plus portable non-security settings if present.
fn scan_t3_code(home: &Path, acc: &mut Accumulator) {
    let data = home.join(".t3").join("userdata");
    let database = ["statev2.sqlite", "state.sqlite"]
        .iter()
        .map(|name| data.join(name))
        .find(|path| path.is_file());
    if let Some(database) = database {
        scan_sqlite_client_db(&database, "t3_code", acc);
    }
    for filename in ["settings.json", "config.json", "preferences.json"] {
        let file = data.join(filename);
        if file.is_file() {
            acc.record_source(&file);
            if let Ok(text) = read_bounded(&file) {
                if let Ok(val) = serde_json::from_str::<Value>(&strip_jsonc(&text)) {
                    extract_generic_portable_settings(&val, "t3_code", &file, acc);
                }
            }
        }
    }
}

// --- 6. Orca (picked-only) ---

/// Scans Orca's application directories and versioned `profiles/` folders
/// strictly read-only and size-bounded for repositories, groups, MCP servers,
/// and portable non-security preferences.
fn scan_orca(home: &Path, appdata: Option<&Path>, acc: &mut Accumulator) {
    let mut dirs = app_support_dirs(home, appdata, "com.orca.app", "orca", "Orca");
    dirs.push(home.join(".orca"));
    for dir in dirs {
        if !dir.is_dir() {
            continue;
        }
        scan_orca_dir(&dir, acc);
        let profiles_dir = dir.join("profiles");
        if profiles_dir.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&profiles_dir) {
                for entry in entries.flatten().take(64) {
                    let p = entry.path();
                    if p.is_dir() {
                        scan_orca_dir(&p, acc);
                    } else if p.is_file()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
                    {
                        scan_generic_client_json(&p, "orca", acc);
                    }
                }
            }
        }
    }
}

fn scan_orca_dir(dir: &Path, acc: &mut Accumulator) {
    for filename in [
        "profile.json",
        "config.json",
        "workspace.json",
        "workspaces.json",
        "repositories.json",
        "repos.json",
        "settings.json",
        "mcp.json",
        "state.json",
        "state-v2.json",
    ] {
        let file = dir.join(filename);
        if file.is_file() {
            scan_generic_client_json(&file, "orca", acc);
        }
    }
    for db_name in ["orca.db", "state.sqlite", "statev2.sqlite"] {
        let db_path = dir.join(db_name);
        if db_path.is_file() {
            scan_sqlite_client_db(&db_path, "orca", acc);
        }
    }
}

// --- Portable non-security settings extractors ---

fn map_theme_string(raw: &str) -> Option<&'static str> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if lower == "system" || lower == "auto" {
        return Some("system");
    }
    if lower.contains("light") {
        return Some("light");
    }
    if lower.contains("dark")
        || lower.contains("night")
        || lower.contains("monokai")
        || lower.contains("dracula")
    {
        return Some("dark");
    }
    None
}

fn map_tab_width(n: i64) -> Option<i64> {
    match n {
        2 | 4 | 8 => Some(n),
        1 | 3 => Some(2),
        5..=7 => Some(4),
        _ => None,
    }
}

fn extract_vscode_portable_settings(val: &Value, source: &str, file: &Path, acc: &mut Accumulator) {
    let Some(obj) = val.as_object() else {
        return;
    };
    if obj
        .get("window.autoDetectColorScheme")
        .and_then(Value::as_bool)
        == Some(true)
    {
        acc.push_setting(
            source,
            "window.autoDetectColorScheme",
            "theme",
            "Theme preference",
            Value::String("system".to_owned()),
            Some(file),
        );
    } else if let Some(theme) = obj
        .get("workbench.colorTheme")
        .and_then(Value::as_str)
        .and_then(map_theme_string)
    {
        acc.push_setting(
            source,
            "workbench.colorTheme",
            "theme",
            "Theme preference",
            Value::String(theme.to_owned()),
            Some(file),
        );
    }

    if let Some((src_key, size)) = obj
        .get("terminal.integrated.fontSize")
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64)))
        .map(|n| ("terminal.integrated.fontSize", n))
        .or_else(|| {
            obj.get("editor.fontSize")
                .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64)))
                .map(|n| ("editor.fontSize", n))
        })
    {
        let clamped = size.clamp(10, 24);
        acc.push_setting(
            source,
            src_key,
            "terminalFontSize",
            "Terminal font size",
            Value::Number(serde_json::Number::from(clamped)),
            Some(file),
        );
    }

    if let Some(tab) = obj
        .get("editor.tabSize")
        .and_then(Value::as_i64)
        .and_then(map_tab_width)
    {
        acc.push_setting(
            source,
            "editor.tabSize",
            "tabWidth",
            "Tab width",
            Value::Number(serde_json::Number::from(tab)),
            Some(file),
        );
    }

    if let Some(wrap) = obj.get("editor.wordWrap").and_then(Value::as_str) {
        let enabled = match wrap.trim().to_ascii_lowercase().as_str() {
            "on" | "bounded" | "wordwrapcolumn" => Some(true),
            "off" => Some(false),
            _ => None,
        };
        if let Some(b) = enabled {
            acc.push_setting(
                source,
                "editor.wordWrap",
                "diffWordWrap",
                "Diff word wrap",
                Value::Bool(b),
                Some(file),
            );
        }
    }

    if let Some(side_by_side) = obj
        .get("diffEditor.renderSideBySide")
        .and_then(Value::as_bool)
    {
        acc.push_setting(
            source,
            "diffEditor.renderSideBySide",
            "diffLayout",
            "Diff layout",
            Value::String(if side_by_side { "split" } else { "unified" }.to_owned()),
            Some(file),
        );
    }

    if let Some(side) = obj
        .get("workbench.sideBar.location")
        .and_then(Value::as_str)
    {
        let lower = side.trim().to_ascii_lowercase();
        if lower == "left" || lower == "right" {
            acc.push_setting(
                source,
                "workbench.sideBar.location",
                "sidebarSide",
                "Sidebar position",
                Value::String(lower),
                Some(file),
            );
        }
    }

    if let Some((src_key, font)) = obj
        .get("terminal.integrated.fontFamily")
        .and_then(Value::as_str)
        .map(|s| ("terminal.integrated.fontFamily", s))
        .or_else(|| {
            obj.get("editor.fontFamily")
                .and_then(Value::as_str)
                .map(|s| ("editor.fontFamily", s))
        })
    {
        let trimmed = font.trim();
        if !trimmed.is_empty() {
            acc.push_setting(
                source,
                src_key,
                "fontMono",
                "Monospace font",
                Value::String(trimmed.to_owned()),
                Some(file),
            );
        }
    }
}

fn extract_generic_portable_settings(
    val: &Value,
    source: &str,
    file: &Path,
    acc: &mut Accumulator,
) {
    let Some(obj) = val.as_object() else {
        return;
    };
    let settings_obj = obj
        .get("settings")
        .or_else(|| obj.get("preferences"))
        .and_then(Value::as_object)
        .unwrap_or(obj);

    for key in ["theme", "colorTheme", "appearance"] {
        if let Some(theme) = settings_obj
            .get(key)
            .and_then(Value::as_str)
            .and_then(map_theme_string)
        {
            acc.push_setting(
                source,
                key,
                "theme",
                "Theme preference",
                Value::String(theme.to_owned()),
                Some(file),
            );
            break;
        }
    }

    for key in ["terminalFontSize", "fontSize", "editorFontSize"] {
        if let Some(size) = settings_obj
            .get(key)
            .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64)))
        {
            acc.push_setting(
                source,
                key,
                "terminalFontSize",
                "Terminal font size",
                Value::Number(serde_json::Number::from(size.clamp(10, 24))),
                Some(file),
            );
            break;
        }
    }

    for key in ["tabWidth", "tabSize"] {
        if let Some(tab) = settings_obj
            .get(key)
            .and_then(Value::as_i64)
            .and_then(map_tab_width)
        {
            acc.push_setting(
                source,
                key,
                "tabWidth",
                "Tab width",
                Value::Number(serde_json::Number::from(tab)),
                Some(file),
            );
            break;
        }
    }

    for key in ["diffWordWrap", "wordWrap"] {
        if let Some(v) = settings_obj.get(key) {
            let parsed = v.as_bool().or_else(|| {
                v.as_str()
                    .and_then(|s| match s.trim().to_ascii_lowercase().as_str() {
                        "on" | "true" | "bounded" => Some(true),
                        "off" | "false" => Some(false),
                        _ => None,
                    })
            });
            if let Some(b) = parsed {
                acc.push_setting(
                    source,
                    key,
                    "diffWordWrap",
                    "Diff word wrap",
                    Value::Bool(b),
                    Some(file),
                );
                break;
            }
        }
    }

    for key in ["diffLayout", "diffViewMode"] {
        if let Some(raw) = settings_obj.get(key).and_then(Value::as_str) {
            let mapped = match raw.trim().to_ascii_lowercase().as_str() {
                "split" | "side-by-side" | "side_by_side" => Some("split"),
                "unified" | "inline" => Some("unified"),
                _ => None,
            };
            if let Some(layout) = mapped {
                acc.push_setting(
                    source,
                    key,
                    "diffLayout",
                    "Diff layout",
                    Value::String(layout.to_owned()),
                    Some(file),
                );
                break;
            }
        }
    }

    for key in ["sidebarSide", "sidebarPosition"] {
        if let Some(raw) = settings_obj.get(key).and_then(Value::as_str) {
            let lower = raw.trim().to_ascii_lowercase();
            if lower == "left" || lower == "right" {
                acc.push_setting(
                    source,
                    key,
                    "sidebarSide",
                    "Sidebar position",
                    Value::String(lower),
                    Some(file),
                );
                break;
            }
        }
    }

    for key in ["fontMono", "monoFont", "fontFamily"] {
        if let Some(raw) = settings_obj.get(key).and_then(Value::as_str) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                acc.push_setting(
                    source,
                    key,
                    "fontMono",
                    "Monospace font",
                    Value::String(trimmed.to_owned()),
                    Some(file),
                );
                break;
            }
        }
    }
}

// --- Read-only Claude Code session extractor ---

fn extract_claude_content_text(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => {
            let mut parts = Vec::new();
            for block in blocks {
                if let Some(text) = block.get("text").and_then(Value::as_str) {
                    if !text.trim().is_empty() {
                        parts.push(text.trim());
                    }
                }
            }
            parts.join("\n")
        }
        _ => String::new(),
    }
}

fn scan_claude_code_sessions(home: &Path, acc: &mut Accumulator) {
    let projects_dir = home.join(".claude").join("projects");
    if !projects_dir.is_dir() {
        return;
    }
    let Ok(project_entries) = std::fs::read_dir(&projects_dir) else {
        return;
    };
    let mut scanned_files = 0usize;
    for proj_entry in project_entries.flatten().take(64) {
        let proj_path = proj_entry.path();
        if !proj_path.is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(&proj_path) else {
            continue;
        };
        for file_entry in files.flatten() {
            if scanned_files >= MAX_IMPORTED_SESSIONS {
                return;
            }
            let file_path = file_entry.path();
            if !file_path.is_file()
                || file_path.extension().and_then(|e| e.to_str()) != Some("jsonl")
            {
                continue;
            }
            scanned_files += 1;
            acc.record_source(&file_path);
            let Ok(text) = read_bounded(&file_path) else {
                continue;
            };
            let fallback_id = file_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("session")
                .to_owned();
            let mut session_id = fallback_id;
            let mut repo_path: Option<String> = None;
            let mut first_user = String::new();
            let mut body_parts: Vec<String> = Vec::new();
            let mut turn_count: u32 = 0;

            for line in text.lines().take(MAX_SESSION_MESSAGES * 4) {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(obj) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if let Some(sid) = obj.get("sessionId").and_then(Value::as_str) {
                    if !sid.trim().is_empty() {
                        session_id = sid.trim().to_owned();
                    }
                }
                if repo_path.is_none() {
                    if let Some(cwd) = obj.get("cwd").and_then(Value::as_str) {
                        if !cwd.trim().is_empty() {
                            repo_path = Some(cwd.trim().to_owned());
                        }
                    }
                }
                let kind = obj.get("type").and_then(Value::as_str).unwrap_or_default();
                if kind != "user" && kind != "assistant" {
                    continue;
                }
                let content = obj
                    .pointer("/message/content")
                    .map(extract_claude_content_text)
                    .unwrap_or_default();
                let content = content.trim();
                if content.is_empty() {
                    continue;
                }
                if kind == "user" {
                    turn_count = turn_count.saturating_add(1);
                    if first_user.is_empty() {
                        first_user = content.to_owned();
                    }
                }
                if body_parts.len() < MAX_SESSION_MESSAGES {
                    let role = if kind == "user" { "User" } else { "Assistant" };
                    body_parts.push(format!("{role}: {content}"));
                }
            }
            if body_parts.is_empty() {
                continue;
            }
            let updated_at_ms = std::fs::metadata(&file_path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let raw_title = if first_user.is_empty() {
                format!("Claude Code session {session_id}")
            } else {
                first_user.lines().next().unwrap_or(&first_user).to_owned()
            };
            let raw_body = body_parts.join("\n\n");
            push_redacted_session(
                acc,
                session_id,
                "claude_code",
                &raw_title,
                repo_path,
                updated_at_ms,
                turn_count.max(1),
                &raw_body,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_redacted_session(
    acc: &mut Accumulator,
    id: String,
    source: &str,
    raw_title: &str,
    repo_path: Option<String>,
    updated_at_ms: u64,
    turn_count: u32,
    raw_body: &str,
) {
    let clean_title_full = crate::ledger::redact::full_text(raw_title.trim());
    let clean_body_full = crate::ledger::redact::full_text(raw_body);
    let redacted = clean_title_full != raw_title.trim() || clean_body_full != raw_body;

    let title: String = clean_title_full
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_SESSION_TITLE_CHARS)
        .collect();
    let title = if title.is_empty() {
        format!("Imported {source} session")
    } else {
        title
    };

    let mut body_end = clean_body_full.len().min(MAX_SESSION_BODY_BYTES);
    while body_end > 0 && !clean_body_full.is_char_boundary(body_end) {
        body_end -= 1;
    }
    let transcript_body = clean_body_full[..body_end].to_owned();
    let preview_excerpt: String = transcript_body
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_SESSION_EXCERPT_CHARS)
        .collect();

    acc.push_session(ImportedSessionEntry {
        id,
        source: source.to_owned(),
        title,
        repo_path,
        updated_at_ms,
        turn_count,
        preview_excerpt,
        transcript_body,
        redacted,
    });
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
    if matches!(source, "orca" | "t3_code") {
        extract_generic_portable_settings(&val, source, path, acc);
    }
    let mut folders = ClientFolders {
        file: path,
        client: source,
        seen: BTreeMap::new(),
    };
    extract_generic_repo_tree(&val, &mut folders, source, None, acc, 0);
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
    folders: &mut ClientFolders,
    source: &str,
    current_group: Option<&ClientFolder>,
    acc: &mut Accumulator,
    depth: usize,
) {
    if depth > 16 {
        return;
    }
    match val {
        Value::String(s) => {
            let group = current_group.map(|g| (g.name.as_str(), g.id.as_path()));
            acc.push_repo(s, None, source, group);
        }
        Value::Array(items) => {
            for item in items {
                extract_generic_repo_tree(item, folders, source, current_group, acc, depth + 1);
            }
        }
        Value::Object(map) => {
            let around = current_group.map(|folder| folder.name.as_str());
            let item_name = map
                .get("name")
                .or_else(|| map.get("profileName"))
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
                let explicit_folder = explicit_group.map(|g| folders.folder(None, g, around));
                let effective = explicit_folder.as_ref().or(current_group);
                let group = effective.map(|g| (g.name.as_str(), g.id.as_path()));
                acc.push_repo(raw, item_name, source, group);
            }

            let next_owned = if raw_path.is_none() {
                explicit_group
                    .or(item_name)
                    .map(|name| folders.folder(None, name, around))
            } else {
                explicit_group.map(|name| folders.folder(None, name, around))
            };
            let child_group = next_owned.as_ref().or(current_group);

            for key in GENERIC_FOLDER_KEYS {
                if let Some(child) = map.get(key) {
                    if let Value::Object(proj_map) = child {
                        for (k, v) in proj_map {
                            if k.starts_with('/') || k.contains(":\\") || k.starts_with("file://") {
                                let group = child_group.map(|g| (g.name.as_str(), g.id.as_path()));
                                acc.push_repo(k, None, source, group);
                                extract_mcp_servers_map(v, source, acc);
                                extract_mcp_servers_snake_or_array(v, source, acc);
                            } else {
                                let nested =
                                    folders.folder(None, k, child_group.map(|g| g.name.as_str()));
                                extract_generic_repo_tree(
                                    v,
                                    folders,
                                    source,
                                    Some(&nested),
                                    acc,
                                    depth + 1,
                                );
                            }
                        }
                    } else {
                        extract_generic_repo_tree(
                            child,
                            folders,
                            source,
                            child_group,
                            acc,
                            depth + 1,
                        );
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

    // Extract read-only session records from documented SQLite thread tables
    // (such as T3 Code's `projection_threads` / `projection_messages`).
    scan_sqlite_client_sessions(&conn, path, &tables, source, acc);
}

fn scan_sqlite_client_sessions(
    conn: &Connection,
    path: &Path,
    tables: &[String],
    source: &str,
    acc: &mut Accumulator,
) {
    let thread_table = tables.iter().find(|t| {
        matches!(
            t.to_ascii_lowercase().as_str(),
            "projection_threads" | "threads" | "sessions" | "conversations"
        )
    });
    let Some(thread_table) = thread_table else {
        return;
    };
    let Ok(t_cols) = sqlite_table_columns(conn, thread_table) else {
        return;
    };
    let id_col = ["thread_id", "session_id", "id"]
        .iter()
        .find(|c| t_cols.iter().any(|col| col.eq_ignore_ascii_case(c)))
        .copied();
    let Some(id_col) = id_col else {
        return;
    };
    let title_col = ["title", "name", "summary"]
        .iter()
        .find(|c| t_cols.iter().any(|col| col.eq_ignore_ascii_case(c)))
        .copied();
    let project_col = ["project_id", "workspace_root", "repo_path", "path"]
        .iter()
        .find(|c| t_cols.iter().any(|col| col.eq_ignore_ascii_case(c)))
        .copied();

    // Optional project_id -> workspace_root lookup from projection_projects / projects.
    let mut project_roots: BTreeMap<String, String> = BTreeMap::new();
    if let Some(proj_table) = tables.iter().find(|t| {
        matches!(
            t.to_ascii_lowercase().as_str(),
            "projection_projects" | "projects"
        )
    }) {
        if let Ok(p_cols) = sqlite_table_columns(conn, proj_table) {
            let pid = ["project_id", "id"]
                .iter()
                .find(|c| p_cols.iter().any(|col| col.eq_ignore_ascii_case(c)))
                .copied();
            let proot = ["workspace_root", "root_path", "repo_path", "path"]
                .iter()
                .find(|c| p_cols.iter().any(|col| col.eq_ignore_ascii_case(c)))
                .copied();
            if let (Some(pid), Some(proot)) = (pid, proot) {
                let (rows, _) = read_client_rows(
                    conn,
                    path,
                    proj_table,
                    [Some(pid), Some(proot), None],
                    "",
                    MAX_IMPORT_DB_ROWS,
                );
                for [id, root, _] in rows {
                    if let (Some(id), Some(root)) = (id, root) {
                        project_roots.insert(id, root);
                    }
                }
            }
        }
    }

    // Optional messages lookup keyed by thread_id.
    let mut messages_by_thread: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if let Some(msg_table) = tables.iter().find(|t| {
        matches!(
            t.to_ascii_lowercase().as_str(),
            "projection_messages" | "messages" | "thread_messages"
        )
    }) {
        if let Ok(m_cols) = sqlite_table_columns(conn, msg_table) {
            let tid = ["thread_id", "session_id", "conversation_id"]
                .iter()
                .find(|c| m_cols.iter().any(|col| col.eq_ignore_ascii_case(c)))
                .copied();
            let role = ["role", "sender", "author"]
                .iter()
                .find(|c| m_cols.iter().any(|col| col.eq_ignore_ascii_case(c)))
                .copied();
            let body = ["text", "content", "body", "message"]
                .iter()
                .find(|c| m_cols.iter().any(|col| col.eq_ignore_ascii_case(c)))
                .copied();
            if let (Some(tid), Some(body)) = (tid, body) {
                let (rows, _) = read_client_rows(
                    conn,
                    path,
                    msg_table,
                    [Some(tid), role, Some(body)],
                    "",
                    MAX_IMPORTED_SESSIONS * 8,
                );
                for [thread_id, role_val, body_val] in rows {
                    let (Some(thread_id), Some(body_val)) = (thread_id, body_val) else {
                        continue;
                    };
                    let trimmed = body_val.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let list = messages_by_thread.entry(thread_id).or_default();
                    if list.len() < MAX_SESSION_MESSAGES {
                        let prefix = role_val
                            .as_deref()
                            .map(str::trim)
                            .filter(|r| !r.is_empty())
                            .unwrap_or("Message");
                        list.push(format!("{prefix}: {trimmed}"));
                    }
                }
            }
        }
    }

    let live = if t_cols
        .iter()
        .any(|col| col.eq_ignore_ascii_case("deleted_at"))
    {
        " WHERE \"deleted_at\" IS NULL"
    } else {
        ""
    };
    let (rows, problems) = read_client_rows(
        conn,
        path,
        thread_table,
        [Some(id_col), title_col, project_col],
        live,
        MAX_IMPORTED_SESSIONS,
    );
    for problem in problems {
        acc.push_warning_for(source, problem);
    }
    let mtime_ms = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    for [id, title, proj_or_path] in rows {
        let Some(id) = id else {
            continue;
        };
        let repo_path = proj_or_path.and_then(|v| {
            project_roots
                .get(&v)
                .cloned()
                .or_else(|| (v.starts_with('/') || v.contains(":\\")).then_some(v))
        });
        let msgs = messages_by_thread.remove(&id).unwrap_or_default();
        let turn_count = msgs.len().max(1) as u32;
        let raw_title = title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{source} thread {id}"));
        let raw_body = if msgs.is_empty() {
            raw_title.clone()
        } else {
            msgs.join("\n\n")
        };
        push_redacted_session(
            acc, id, source, &raw_title, repo_path, mtime_ms, turn_count, &raw_body,
        );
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
            enabled: false,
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
                    enabled: false,
                },
                // Duplicate explicitly renamed succeeds
                McpImportItem {
                    name: "waylode".to_owned(),
                    target_name: Some("waylode-codex".to_owned()),
                    command: "waylode-mcp".to_owned(),
                    args: vec!["--read-only".to_owned()],
                    source: "codex".to_owned(),
                    on_conflict: McpConflictPolicy::Rename,
                    enabled: false,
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
                    enabled: false,
                },
                // Redacted entry succeeds
                McpImportItem {
                    name: "clean-fork".to_owned(),
                    target_name: None,
                    command: "clean-mcp".to_owned(),
                    args: vec!["--stdio".to_owned()],
                    source: "fork".to_owned(),
                    on_conflict: McpConflictPolicy::Skip,
                    enabled: false,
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
            enabled: false,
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
            enabled: false,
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

    /// What the preview offers for a remote server, or for a program in a folder
    /// with a space in its name, can be stored.
    #[test]
    fn mcp_import_stores_urls_with_a_query_and_absolute_paths_with_spaces() {
        let item = |command: &str| McpImportItem {
            name: "srv".to_owned(),
            target_name: None,
            command: command.to_owned(),
            args: vec![],
            source: "claude_code".to_owned(),
            on_conflict: McpConflictPolicy::Skip,
            enabled: false,
        };
        let program = if cfg!(windows) {
            r"C:\Program Files (x86)\My Tool\mcp.exe"
        } else {
            "/Applications/My Tool.app/Contents/MacOS/mcp"
        };
        for good in [
            "https://mcp.example.com/mcp?project=abc",
            "http://127.0.0.1:8080/mcp?a=1&b=2#top",
            program,
        ] {
            let mut store = Vec::new();
            let (_, _, failed) = apply_mcp_imports_in_memory(&mut store, &[item(good)]);
            assert!(failed.is_empty(), "{good:?}: {failed:?}");
            assert_eq!(store.len(), 1, "{good:?}");
            assert_eq!(store[0].command, good);
        }
        for bad in [
            "https://",
            "https://mcp.example.com/a b",
            "https://mcp.example.com/\nmcp",
            "my tool",
        ] {
            let mut store = Vec::new();
            let (_, _, failed) = apply_mcp_imports_in_memory(&mut store, &[item(bad)]);
            assert_eq!(failed.len(), 1, "{bad:?}");
            assert!(store.is_empty(), "{bad:?}");
        }
    }

    #[test]
    fn mcp_import_rejects_unsafe_commands_with_metachars_leading_dash_control_or_traversal() {
        let bad_commands = [
            "npx; rm -rf /",
            "node | cat /etc/passwd",
            "$(whoami)",
            "-rf",
            "--eval",
            "../../bin/sh",
            "/usr/local/../../bin/sh",
            "node\n--eval",
            "node\0evil",
            "   ",
        ];
        for bad in bad_commands {
            let mut store = Vec::new();
            let (imported, skipped, failed) = apply_mcp_imports_in_memory(
                &mut store,
                &[McpImportItem {
                    name: "unsafe".to_owned(),
                    target_name: None,
                    command: bad.to_owned(),
                    args: vec![],
                    source: "cursor".to_owned(),
                    on_conflict: McpConflictPolicy::Skip,
                    enabled: false,
                }],
            );
            assert!(imported.is_empty(), "command {bad:?} should be rejected");
            assert!(skipped.is_empty(), "command {bad:?} should fail, not skip");
            assert_eq!(
                failed.len(),
                1,
                "command {bad:?} should produce one failure"
            );
            assert!(store.is_empty(), "store must remain empty for {bad:?}");
        }
    }

    #[test]
    fn apply_workspace_import_confirmed_enforces_confirmation_skips_duplicates_and_fails_closed() {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("tools.json");
        let _env =
            crate::test_support::env::bind_env(&serial).set("WAYLODE_TOOL_CONFIG", &cfg_path);
        crate::tool_config::invalidate_cache();

        let req = WorkspaceImportApplyRequest {
            repositories: vec![],
            settings: vec![],
            sessions: vec![],
            mcp_servers: vec![McpImportItem {
                name: "waylode".to_owned(),
                target_name: None,
                command: "waylode-mcp".to_owned(),
                args: vec!["--stdio".to_owned()],
                source: "cursor".to_owned(),
                on_conflict: McpConflictPolicy::Skip,
                enabled: false,
            }],
        };

        // 1. Declining confirmation refuses and writes nothing to disk.
        let saw_prompt = std::cell::RefCell::new(String::new());
        let declined = apply_workspace_import_confirmed(req.clone(), &|title, body| {
            assert!(title.contains("Import MCP"));
            *saw_prompt.borrow_mut() = body.to_owned();
            false
        });
        assert!(declined.is_err());
        assert!(saw_prompt.borrow().contains("waylode-mcp"));
        assert!(saw_prompt.borrow().contains("--stdio"));
        assert!(
            !cfg_path.exists(),
            "declined import must not create tools.json"
        );

        // 2. Approving confirmation persists atomically and round-trips cleanly.
        let approved = apply_workspace_import_confirmed(req.clone(), &|_, _| true).unwrap();
        assert_eq!(approved.imported_mcp_servers.len(), 1);
        assert_eq!(approved.imported_mcp_servers[0].name, "waylode");
        assert!(cfg_path.exists());
        let saved = saved_mcp_servers().unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].command, "waylode-mcp");
        assert_eq!(saved[0].args, vec!["--stdio"]);

        // 3. Re-importing a duplicate skips without prompting again.
        let duplicate = apply_workspace_import_confirmed(req.clone(), &|_, _| {
            panic!("confirm must not be called when all MCP entries are skipped");
        })
        .unwrap();
        assert!(duplicate.imported_mcp_servers.is_empty());
        assert_eq!(duplicate.skipped_mcp_servers.len(), 1);

        // 4. Unreadable tools.json fails closed before prompting and leaves file untouched.
        std::fs::write(&cfg_path, "{ not valid json").unwrap();
        crate::tool_config::invalidate_cache();
        let unreadable = apply_workspace_import_confirmed(
            WorkspaceImportApplyRequest {
                repositories: vec![],
                settings: vec![],
                sessions: vec![],
                mcp_servers: vec![McpImportItem {
                    name: "second".to_owned(),
                    target_name: None,
                    command: "npx".to_owned(),
                    args: vec!["@modelcontextprotocol/server-filesystem".to_owned()],
                    source: "claude_code".to_owned(),
                    on_conflict: McpConflictPolicy::Skip,
                    enabled: false,
                }],
            },
            &|_, _| panic!("confirm must not be called when tools.json is unreadable"),
        );
        assert!(unreadable.is_err());
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            "{ not valid json"
        );
    }
}
