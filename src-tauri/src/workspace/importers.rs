//! Read-only, non-destructive importers for migrating repositories, workspace
//! groups, and MCP server entries from VS Code / Cursor (`.code-workspace`
//! JSONC + `~/.cursor/mcp.json`), GitKraken recent profiles, Claude Code
//! (`~/.claude.json`), and Codex (`~/.codex/config.toml`).
//!
//! Never mutates any external configuration file.

use crate::ipc_error::{CommandError, IpcError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_IMPORT_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_MCP_IMPORT_ENTRIES: usize = 128;
const MAX_MCP_NAME_BYTES: usize = 128;
const MAX_MCP_ARGS: usize = 64;
const MAX_MCP_ARG_BYTES: usize = 4096;
const WAYLODE_MCP_CONFIG_FILENAME: &str = "mcp-servers.json";
const WAYLODE_MCP_CONFIG_VERSION: u32 = 1;

static MCP_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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
    #[serde(default)]
    pub sources: Vec<String>,
    pub group: Option<String>,
    pub exists: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedMcpEntry {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub source: String,
    #[serde(default)]
    pub has_redacted_secrets: bool,
    #[serde(default)]
    pub omitted_env_keys: Vec<String>,
}

/// Outcome for an individual MCP server that was skipped or rejected during import.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpImportItemOutcome {
    pub name: String,
    pub source: String,
    pub reason: String,
}

/// Structured receipt returned after persisting selected MCP servers into Waylode's
/// managed MCP configuration file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpImportReceipt {
    pub config_path: String,
    pub saved: Vec<ImportedMcpEntry>,
    pub skipped: Vec<McpImportItemOutcome>,
    pub rejected: Vec<McpImportItemOutcome>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportSourceFilter {
    All,
    Vscode,
    Cursor,
    GitKraken,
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

/// Validates and atomically persists selected MCP server entries into Waylode's
/// managed MCP config (`mcp-servers.json`) without mutating external agent files.
#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_workspace_import_apply_mcp(
    entries: Vec<ImportedMcpEntry>,
) -> Result<McpImportReceipt, IpcError> {
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_workspace_import_apply_mcp"), move || {
            apply_imported_mcp_servers(entries)
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("workspace MCP import task failed: {e}")))?
}

/// Resolves the Waylode-managed MCP config path beside `tools.json`.
pub fn waylode_mcp_config_path() -> Result<PathBuf, CommandError> {
    let tools_path = crate::tool_config::config_path().map_err(CommandError::plain)?;
    let parent = tools_path
        .parent()
        .ok_or_else(|| CommandError::plain("Cannot resolve Waylode config directory"))?;
    Ok(parent.join(WAYLODE_MCP_CONFIG_FILENAME))
}

/// Persists validated MCP server entries into Waylode's managed MCP config file.
pub fn apply_imported_mcp_servers(
    entries: Vec<ImportedMcpEntry>,
) -> Result<McpImportReceipt, CommandError> {
    let target_path = waylode_mcp_config_path()?;
    apply_imported_mcp_servers_to_path(entries, &target_path)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedMcpServer {
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WaylodeMcpConfigFile {
    #[serde(default = "default_mcp_config_version")]
    version: u32,
    #[serde(rename = "mcpServers", default)]
    mcp_servers: BTreeMap<String, PersistedMcpServer>,
}

fn default_mcp_config_version() -> u32 {
    WAYLODE_MCP_CONFIG_VERSION
}

impl Default for WaylodeMcpConfigFile {
    fn default() -> Self {
        Self {
            version: WAYLODE_MCP_CONFIG_VERSION,
            mcp_servers: BTreeMap::new(),
        }
    }
}

fn contains_redacted_placeholder(text: &str) -> bool {
    if text.to_ascii_uppercase().contains("[REDACTED") {
        return true;
    }
    let mut rest = text;
    while let Some(idx) = rest.find("… (") {
        let after = &rest[idx + "… (".len()..];
        let digit_len = after.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digit_len > 0 && after[digit_len..].starts_with(" chars)") {
            return true;
        }
        rest = after;
    }
    false
}

fn validate_mcp_command(raw: &str) -> Result<String, String> {
    let cmd = raw.trim();
    if cmd.is_empty() || cmd.len() > 512 {
        return Err("MCP server command must be 1..=512 characters.".to_owned());
    }
    if cmd.starts_with("http://") || cmd.starts_with("https://") {
        if cmd.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(
                "MCP server URL cannot contain whitespace or control characters.".to_owned(),
            );
        }
        url::Url::parse(cmd).map_err(|e| format!("Invalid MCP server URL: {e}"))?;
        return Ok(cmd.to_owned());
    }
    crate::tool_config::validate_custom_launcher_binary(cmd)
        .map_err(|e| e.replace("Custom launcher binary", "MCP server command"))
}

fn validate_imported_mcp_entry(entry: &ImportedMcpEntry) -> Result<ImportedMcpEntry, String> {
    let name = entry.name.trim();
    if name.is_empty() || name.len() > MAX_MCP_NAME_BYTES {
        return Err(format!(
            "MCP server name must be 1..={MAX_MCP_NAME_BYTES} characters."
        ));
    }
    if name.chars().any(|c| c.is_control()) {
        return Err("MCP server name cannot contain control characters.".to_owned());
    }

    if entry.has_redacted_secrets
        || contains_redacted_placeholder(&entry.command)
        || entry.args.iter().any(|a| contains_redacted_placeholder(a))
        || dc_redact::redact_secrets_report(&entry.command).spans > 0
        || entry
            .args
            .iter()
            .any(|a| dc_redact::redact_secrets_report(a).spans > 0)
    {
        return Err(
            "Contains redacted secret placeholder; configure credentials via environment variables manually."
                .to_owned(),
        );
    }

    let command = validate_mcp_command(&entry.command)?;

    if entry.args.len() > MAX_MCP_ARGS {
        return Err(format!(
            "MCP server '{name}' exceeds {MAX_MCP_ARGS} arguments."
        ));
    }
    let mut args = Vec::with_capacity(entry.args.len());
    for arg in &entry.args {
        if arg.len() > MAX_MCP_ARG_BYTES {
            return Err(format!(
                "MCP server '{name}' has an argument exceeding {MAX_MCP_ARG_BYTES} bytes."
            ));
        }
        if arg.chars().any(|c| c == '\0' || c == '\r' || c == '\n') {
            return Err(format!(
                "MCP server '{name}' argument contains NUL or newline characters."
            ));
        }
        args.push(arg.clone());
    }

    let source = entry.source.trim();
    let clean_source = if source.is_empty() {
        "imported".to_owned()
    } else {
        source.to_owned()
    };

    Ok(ImportedMcpEntry {
        name: name.to_owned(),
        command,
        args,
        source: clean_source,
        has_redacted_secrets: false,
        omitted_env_keys: entry
            .omitted_env_keys
            .iter()
            .map(|k| k.trim())
            .filter(|k| !k.is_empty() && !k.chars().any(|c| c.is_control()))
            .map(str::to_owned)
            .collect(),
    })
}

fn write_mcp_config_atomic(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", target.display()))?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("create config directory {}: {e}", parent.display()))?;

    if let Ok(meta) = std::fs::symlink_metadata(target) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to write through symlink {}",
                target.display()
            ));
        }
        if !meta.is_file() {
            return Err(format!("{} is not a regular file", target.display()));
        }
    }

    let seq = MCP_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(WAYLODE_MCP_CONFIG_FILENAME);
    let tmp = parent.join(format!(".{file_name}.tmp.{pid}.{seq}"));

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }

    let mut file = opts
        .open(&tmp)
        .map_err(|e| format!("create temp config {}: {e}", tmp.display()))?;
    let write_res = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write temp config {}: {err}", tmp.display()));
    }

    if let Err(err) = std::fs::rename(&tmp, target) {
        #[cfg(windows)]
        {
            if target.is_file() {
                let _ = std::fs::remove_file(target);
                if std::fs::rename(&tmp, target).is_ok() {
                    return Ok(());
                }
            }
        }
        let _ = std::fs::remove_file(&tmp);
        return Err(format!(
            "rename {} -> {}: {err}",
            tmp.display(),
            target.display()
        ));
    }

    #[cfg(unix)]
    if let Ok(dir_handle) = std::fs::File::open(parent) {
        let _ = dir_handle.sync_all();
    }
    Ok(())
}

/// Validates, deduplicates, and atomically writes selected MCP server entries to
/// `target_path` without touching any external IDE or agent config files.
pub fn apply_imported_mcp_servers_to_path(
    entries: Vec<ImportedMcpEntry>,
    target_path: &Path,
) -> Result<McpImportReceipt, CommandError> {
    if entries.len() > MAX_MCP_IMPORT_ENTRIES {
        return Err(CommandError::plain(format!(
            "At most {MAX_MCP_IMPORT_ENTRIES} MCP servers may be imported at once."
        )));
    }

    let mut config = if target_path.is_file() {
        let text = read_bounded(target_path).map_err(CommandError::plain)?;
        serde_json::from_str::<WaylodeMcpConfigFile>(&text).map_err(|e| {
            CommandError::plain(format!(
                "Existing Waylode MCP config {} is invalid JSON: {e}",
                target_path.display()
            ))
        })?
    } else {
        WaylodeMcpConfigFile::default()
    };

    let mut receipt = McpImportReceipt {
        config_path: target_path.display().to_string(),
        ..Default::default()
    };
    let mut batch_seen: HashSet<String> = HashSet::new();

    for raw_entry in entries {
        let clean = match validate_imported_mcp_entry(&raw_entry) {
            Ok(valid) => valid,
            Err(reason) => {
                receipt.rejected.push(McpImportItemOutcome {
                    name: raw_entry.name.trim().to_owned(),
                    source: raw_entry.source.trim().to_owned(),
                    reason,
                });
                continue;
            }
        };

        if !batch_seen.insert(clean.name.clone()) {
            receipt.skipped.push(McpImportItemOutcome {
                name: clean.name,
                source: clean.source,
                reason: "Duplicate server name in import selection.".to_owned(),
            });
            continue;
        }

        let persisted = PersistedMcpServer {
            command: clean.command.clone(),
            args: clean.args.clone(),
            source: clean.source.clone(),
        };

        if let Some(existing) = config.mcp_servers.get(&clean.name) {
            if existing.command == persisted.command && existing.args == persisted.args {
                receipt.skipped.push(McpImportItemOutcome {
                    name: clean.name,
                    source: clean.source,
                    reason: "Already saved in Waylode MCP config.".to_owned(),
                });
                continue;
            }
        }

        if !clean.omitted_env_keys.is_empty() {
            receipt.warnings.push(format!(
                "MCP server '{}' requires manual environment setup ({}).",
                clean.name,
                clean.omitted_env_keys.join(", ")
            ));
        }

        config.mcp_servers.insert(clean.name.clone(), persisted);
        receipt.saved.push(clean);
    }

    if !receipt.saved.is_empty() {
        let mut serialized = serde_json::to_string_pretty(&config)
            .map_err(|e| CommandError::plain(format!("serialize Waylode MCP config: {e}")))?;
        serialized.push('\n');
        write_mcp_config_atomic(target_path, serialized.as_bytes()).map_err(CommandError::plain)?;
    }

    Ok(receipt)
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

    Ok(acc.finish())
}

#[derive(Default)]
struct Accumulator {
    scanned_sources: BTreeSet<String>,
    seen_repos: HashMap<String, usize>,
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
        let clean_group = group
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .map(str::to_owned);
        if let Some(&idx) = self.seen_repos.get(&path_str) {
            let existing = &mut self.repositories[idx];
            if !existing.sources.iter().any(|s| s == source) {
                existing.sources.push(source.to_owned());
            }
            if existing.group.is_none() && clean_group.is_some() {
                existing.group = clean_group;
            }
            return;
        }
        let derived_name = name
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .or_else(|| path.file_name().and_then(|n| n.to_str()).map(str::to_owned))
            .unwrap_or_else(|| path_str.clone());
        let idx = self.repositories.len();
        self.seen_repos.insert(path_str.clone(), idx);
        self.repositories.push(ImportedRepoEntry {
            exists: path.is_dir(),
            path: path_str,
            name: derived_name,
            source: source.to_owned(),
            sources: vec![source.to_owned()],
            group: clean_group,
        });
    }

    fn push_mcp(
        &mut self,
        name: &str,
        command: &str,
        args: Vec<String>,
        source: &str,
        omitted_env_keys: Vec<String>,
    ) {
        let name = name.trim();
        let cmd_report = dc_redact::redact_secrets_report(command.trim());
        let command = cmd_report.text;
        if name.is_empty() || command.is_empty() {
            return;
        }
        let mut has_redacted_secrets =
            cmd_report.spans > 0 || contains_redacted_placeholder(&command);
        let clean_args: Vec<String> = args
            .into_iter()
            .map(|a| {
                let report = dc_redact::redact_secrets_report(&a);
                if report.spans > 0 || contains_redacted_placeholder(&report.text) {
                    has_redacted_secrets = true;
                }
                report.text
            })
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
            has_redacted_secrets,
            omitted_env_keys,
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
            sources: vec![source.to_owned()],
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
        let omitted_env_keys = spec
            .get("env")
            .and_then(Value::as_object)
            .map(|obj| {
                let mut keys: Vec<String> = obj.keys().cloned().collect();
                keys.sort();
                keys
            })
            .unwrap_or_default();
        acc.push_mcp(name, command, args, source, omitted_env_keys);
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
        acc.push_mcp(&m.name, &m.command, m.args, "codex", m.omitted_env_keys);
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
        omitted_env_keys: BTreeSet<String>,
    }

    let mut repos = Vec::new();
    let mut mcps: std::collections::BTreeMap<String, PendingMcp> =
        std::collections::BTreeMap::new();
    let mut current_mcp: Option<String> = None;
    let mut current_mcp_env: Option<String> = None;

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
            current_mcp_env = None;
            if let Some(rest) = header.strip_prefix("mcp_servers.") {
                let server = unquote_toml_key(rest.split('.').next().unwrap_or(rest));
                if !server.is_empty() {
                    if rest.ends_with(".env") {
                        current_mcp_env = Some(server.clone());
                        mcps.entry(server).or_default();
                    } else if !rest.contains(".env") {
                        current_mcp = Some(server.clone());
                        mcps.entry(server).or_default();
                    }
                }
            } else if let Some(rest) = header.strip_prefix("projects.") {
                let proj = unquote_toml_key(rest);
                if !proj.is_empty() {
                    repos.push(proj);
                }
            }
            continue;
        }
        if let Some(ref server) = current_mcp_env {
            if let Some((key, _val)) = line.split_once('=') {
                let key = unquote_toml_key(key);
                if !key.is_empty() {
                    mcps.entry(server.clone())
                        .or_default()
                        .omitted_env_keys
                        .insert(key);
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
            let cmd_report = dc_redact::redact_secrets_report(&command);
            let mut has_redacted_secrets =
                cmd_report.spans > 0 || contains_redacted_placeholder(&cmd_report.text);
            let args: Vec<String> = spec
                .args
                .into_iter()
                .map(|a| {
                    let report = dc_redact::redact_secrets_report(&a);
                    if report.spans > 0 || contains_redacted_placeholder(&report.text) {
                        has_redacted_secrets = true;
                    }
                    report.text
                })
                .collect();
            Some(ImportedMcpEntry {
                name,
                command: cmd_report.text,
                args,
                source: "codex".to_owned(),
                has_redacted_secrets,
                omitted_env_keys: spec.omitted_env_keys.into_iter().collect(),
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

        // Overlapping repository paths across tools must be deduplicated while
        // preserving every source tag and the first non-empty group.
        assert_eq!(
            preview.repositories.len(),
            3,
            "expected 3 unique repos, got {:?}",
            preview.repositories
        );
        let unique_paths: BTreeSet<&str> = preview
            .repositories
            .iter()
            .map(|r| r.path.as_str())
            .collect();
        assert_eq!(unique_paths.len(), preview.repositories.len());

        let alpha = preview
            .repositories
            .iter()
            .find(|r| r.path == repo_a.to_string_lossy())
            .expect("repo-a present");
        assert_eq!(alpha.source, "vscode");
        assert_eq!(alpha.sources, vec!["vscode", "claude_code"]);
        assert_eq!(alpha.group.as_deref(), Some("team"));
        assert_eq!(alpha.name, "Alpha");
        assert!(alpha.exists);

        let beta = preview
            .repositories
            .iter()
            .find(|r| r.path == repo_b.to_string_lossy())
            .expect("repo-b present");
        assert_eq!(beta.source, "vscode");
        assert_eq!(beta.sources, vec!["vscode", "gitkraken"]);
        assert_eq!(beta.group.as_deref(), Some("team"));
        assert!(beta.exists);

        let gamma = preview
            .repositories
            .iter()
            .find(|r| r.path == repo_c.to_string_lossy())
            .expect("repo-c present");
        assert_eq!(gamma.source, "gitkraken");
        assert_eq!(gamma.sources, vec!["gitkraken", "codex"]);
        assert_eq!(gamma.group.as_deref(), Some("Work"));
        assert!(gamma.exists);

        let cursor_waylode = preview
            .mcp_servers
            .iter()
            .find(|m| m.source == "cursor" && m.name == "waylode")
            .expect("cursor waylode MCP present");
        assert_eq!(cursor_waylode.command, "waylode-mcp");
        assert_eq!(cursor_waylode.omitted_env_keys, vec!["API_KEY"]);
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
        assert_eq!(preview.repositories[0].sources, vec!["code_workspace"]);

        assert!(ImportSourceFilter::parse(Some("unknown_ide")).is_err());
    }

    #[test]
    fn apply_imported_mcp_servers_validates_deduplicates_and_writes_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("mcp-servers.json");

        let redacted_arg = dc_redact::redact_secrets("sk-proj-secret1234567890abcdef");
        let entries = vec![
            ImportedMcpEntry {
                name: "waylode".to_owned(),
                command: "waylode-mcp".to_owned(),
                args: vec!["--stdio".to_owned()],
                source: "cursor".to_owned(),
                has_redacted_secrets: false,
                omitted_env_keys: vec!["API_KEY".to_owned()],
            },
            // Duplicate name within the same batch -> skipped
            ImportedMcpEntry {
                name: "waylode".to_owned(),
                command: "waylode-mcp".to_owned(),
                args: vec!["--stdio".to_owned()],
                source: "codex".to_owned(),
                has_redacted_secrets: false,
                omitted_env_keys: vec![],
            },
            // Unsafe shell metacharacter in command -> rejected
            ImportedMcpEntry {
                name: "evil".to_owned(),
                command: "sh; rm -rf /".to_owned(),
                args: vec![],
                source: "cursor".to_owned(),
                has_redacted_secrets: false,
                omitted_env_keys: vec![],
            },
            // Empty name -> rejected
            ImportedMcpEntry {
                name: "   ".to_owned(),
                command: "node".to_owned(),
                args: vec!["srv.js".to_owned()],
                source: "claude_code".to_owned(),
                has_redacted_secrets: false,
                omitted_env_keys: vec![],
            },
            // Redacted secret placeholder in args -> rejected
            ImportedMcpEntry {
                name: "redacted-srv".to_owned(),
                command: "node".to_owned(),
                args: vec![format!("--token={redacted_arg}")],
                source: "claude_code".to_owned(),
                has_redacted_secrets: false,
                omitted_env_keys: vec![],
            },
        ];

        let receipt = apply_imported_mcp_servers_to_path(entries, &target).unwrap();
        assert_eq!(receipt.saved.len(), 1);
        assert_eq!(receipt.saved[0].name, "waylode");
        assert_eq!(receipt.skipped.len(), 1);
        assert_eq!(receipt.skipped[0].name, "waylode");
        assert_eq!(receipt.rejected.len(), 3);
        assert!(receipt
            .rejected
            .iter()
            .any(|r| r.name == "evil" && r.reason.contains("metacharacters")));
        assert!(receipt
            .rejected
            .iter()
            .any(|r| r.name == "redacted-srv" && r.reason.contains("redacted secret")));
        assert_eq!(receipt.warnings.len(), 1);
        assert!(receipt.warnings[0].contains("API_KEY"));

        // Verify persisted JSON file content and that no temp files remain.
        let disk_raw = std::fs::read_to_string(&target).unwrap();
        let disk_val: Value = serde_json::from_str(&disk_raw).unwrap();
        assert_eq!(disk_val["version"], 1);
        assert_eq!(disk_val["mcpServers"]["waylode"]["command"], "waylode-mcp");
        assert!(disk_val["mcpServers"].get("evil").is_none());
        assert!(disk_val["mcpServers"].get("redacted-srv").is_none());
        let dir_entries: Vec<_> = std::fs::read_dir(dir.path()).unwrap().flatten().collect();
        assert_eq!(dir_entries.len(), 1, "no leftover temp files");

        // Re-importing the exact same server is idempotent (skipped, not rewritten).
        let second = apply_imported_mcp_servers_to_path(
            vec![ImportedMcpEntry {
                name: "waylode".to_owned(),
                command: "waylode-mcp".to_owned(),
                args: vec!["--stdio".to_owned()],
                source: "cursor".to_owned(),
                has_redacted_secrets: false,
                omitted_env_keys: vec![],
            }],
            &target,
        )
        .unwrap();
        assert!(second.saved.is_empty());
        assert_eq!(second.skipped.len(), 1);
        assert!(second.rejected.is_empty());
    }
}
