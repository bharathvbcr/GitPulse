//! Read-only, non-destructive importers for migrating repositories, workspace
//! groups, Git author profiles, SSH key path references, and MCP server entries
//! from all 6 major desktop Git clients (GitKraken, Tower, Fork, Sublime Merge,
//! GitHub Desktop, lazygit) plus AI editors (VS Code / Cursor, Claude Code,
//! Codex).
//!
//! Never mutates any external configuration file, `~/.gitconfig`, or `~/.ssh/`.

use crate::ipc_error::{CommandError, IpcError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

pub(crate) const MAX_IMPORT_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_XML_NODES: usize = 32_768;
const MAX_XML_DEPTH: usize = 64;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceImportPreview {
    pub scanned_sources: Vec<String>,
    #[serde(default)]
    pub detected_clients: Vec<DetectedClientSummary>,
    pub repositories: Vec<ImportedRepoEntry>,
    #[serde(default)]
    pub git_profiles: Vec<ImportedGitProfile>,
    pub mcp_servers: Vec<ImportedMcpEntry>,
    pub warnings: Vec<String>,
}

/// Summary of a detected external Git client or AI editor discovered during a
/// read-only scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedClientSummary {
    pub id: String,
    pub label: String,
    /// `"git_client"` or `"ai_editor"`.
    pub kind: String,
    pub detected: bool,
    pub repo_count: usize,
    pub profile_count: usize,
    pub mcp_count: usize,
    pub source_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedRepoEntry {
    pub path: String,
    pub name: String,
    pub source: String,
    pub group: Option<String>,
    pub exists: bool,
    /// Optional classification such as `"workspace"`, `"bookmark"`, or `"recent"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// Read-only Git author identity and validated SSH path/agent reference
/// discovered from an external Git client. Never stores SSH private key
/// contents or passphrases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedGitProfile {
    pub id: String,
    pub name: String,
    pub author_name: Option<String>,
    pub author_email: Option<String>,
    pub signing_key: Option<String>,
    pub ssh_key_path: Option<String>,
    pub ssh_key_exists: bool,
    pub use_ssh_agent: Option<bool>,
    pub source: String,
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
    Tower,
    Fork,
    SublimeMerge,
    GithubDesktop,
    Lazygit,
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
            "tower" => Ok(Self::Tower),
            "fork" => Ok(Self::Fork),
            "sublime_merge" | "sublimemerge" | "smerge" => Ok(Self::SublimeMerge),
            "github_desktop" | "githubdesktop" => Ok(Self::GithubDesktop),
            "lazygit" => Ok(Self::Lazygit),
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

    if filter.includes(ImportSourceFilter::Tower) {
        scan_tower(home, appdata, &mut acc);
    }

    if filter.includes(ImportSourceFilter::Fork) {
        scan_fork(home, appdata, &mut acc);
    }

    if filter.includes(ImportSourceFilter::SublimeMerge) {
        scan_sublime_merge(home, appdata, &mut acc);
    }

    if filter.includes(ImportSourceFilter::GithubDesktop) {
        scan_github_desktop(home, appdata, &mut acc);
    }

    if filter.includes(ImportSourceFilter::Lazygit) {
        scan_lazygit(home, appdata, &mut acc);
    }

    if filter.includes(ImportSourceFilter::ClaudeCode) {
        let claude_json = home.join(".claude.json");
        if claude_json.exists() || std::fs::symlink_metadata(&claude_json).is_ok() {
            scan_claude_json(&claude_json, &mut acc);
        }
        let claude_mcp = home.join(".claude/mcp.json");
        if claude_mcp.exists() || std::fs::symlink_metadata(&claude_mcp).is_ok() {
            scan_mcp_json_file(&claude_mcp, "claude_code", &mut acc);
        }
    }

    if filter.includes(ImportSourceFilter::Codex) {
        let codex_toml = home.join(".codex/config.toml");
        if codex_toml.exists() || std::fs::symlink_metadata(&codex_toml).is_ok() {
            scan_codex_toml(&codex_toml, &mut acc);
        }
    }

    Ok(acc.finish())
}

const KNOWN_CLIENTS: &[(&str, &str, &str)] = &[
    ("gitkraken", "GitKraken", "git_client"),
    ("tower", "Tower", "git_client"),
    ("fork", "Fork", "git_client"),
    ("sublime_merge", "Sublime Merge", "git_client"),
    ("github_desktop", "GitHub Desktop", "git_client"),
    ("lazygit", "lazygit", "git_client"),
    ("vscode", "VS Code", "ai_editor"),
    ("cursor", "Cursor", "ai_editor"),
    ("claude_code", "Claude Code", "ai_editor"),
    ("codex", "Codex", "ai_editor"),
];

type ProfileIdentityKey = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<bool>,
);

#[derive(Default)]
struct Accumulator {
    scanned_sources: BTreeSet<String>,
    client_sources: BTreeMap<String, BTreeSet<String>>,
    seen_repos: BTreeMap<(String, String), usize>,
    repositories: Vec<ImportedRepoEntry>,
    seen_profiles: BTreeSet<ProfileIdentityKey>,
    used_profile_ids: BTreeSet<String>,
    git_profiles: Vec<ImportedGitProfile>,
    seen_mcps: BTreeSet<(String, String, String)>,
    mcp_servers: Vec<ImportedMcpEntry>,
    warnings: Vec<String>,
}

impl Accumulator {
    fn record_source(&mut self, path: &Path) {
        self.scanned_sources.insert(path.display().to_string());
    }

    fn record_client_source(&mut self, client_id: &str, path: &Path) {
        let rendered = path.display().to_string();
        self.scanned_sources.insert(rendered.clone());
        self.client_sources
            .entry(client_id.to_owned())
            .or_default()
            .insert(rendered);
    }

    fn push_repo(&mut self, raw_path: &str, name: Option<&str>, source: &str, group: Option<&str>) {
        self.push_repo_with_kind(raw_path, name, source, group, None);
    }

    fn push_repo_with_kind(
        &mut self,
        raw_path: &str,
        name: Option<&str>,
        source: &str,
        group: Option<&str>,
        kind: Option<&str>,
    ) {
        let Some(resolved) = normalize_repo_path(raw_path, None) else {
            return;
        };
        self.push_resolved_repo_with_kind(&resolved, name, source, group, kind);
    }

    fn push_resolved_repo_with_kind(
        &mut self,
        path: &Path,
        name: Option<&str>,
        source: &str,
        group: Option<&str>,
        kind: Option<&str>,
    ) {
        let path_str = path.to_string_lossy().into_owned();
        if path_str.trim().is_empty() {
            return;
        }
        let explicit_name = name
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(redact_text);
        let derived_name = explicit_name
            .clone()
            .or_else(|| path.file_name().and_then(|n| n.to_str()).map(redact_text))
            .unwrap_or_else(|| redact_text(&path_str));
        let clean_group = group
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .map(redact_text);

        let key = (source.to_owned(), path_str.clone());
        if let Some(&existing_idx) = self.seen_repos.get(&key) {
            let existing = &mut self.repositories[existing_idx];
            let incoming_prio = repo_kind_priority(kind);
            let existing_prio = repo_kind_priority(existing.kind.as_deref());
            if incoming_prio > existing_prio {
                existing.kind = kind.map(str::to_owned);
                if clean_group.is_some() {
                    existing.group = clean_group;
                }
                if let Some(n) = explicit_name {
                    existing.name = n;
                }
            } else if incoming_prio == existing_prio
                && existing.group.is_none()
                && clean_group.is_some()
            {
                existing.group = clean_group;
            }
            return;
        }

        let idx = self.repositories.len();
        self.seen_repos.insert(key, idx);
        self.repositories.push(ImportedRepoEntry {
            exists: path.is_dir(),
            path: path_str,
            name: derived_name,
            source: source.to_owned(),
            group: clean_group,
            kind: kind.map(str::to_owned),
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn push_profile(
        &mut self,
        name: &str,
        author_name: Option<&str>,
        author_email: Option<&str>,
        signing_key: Option<&str>,
        raw_ssh_key_path: Option<&str>,
        use_ssh_agent: Option<bool>,
        source: &str,
    ) {
        let clean_name = redact_text(name.trim());
        let clean_author = author_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(redact_text);
        let clean_email = author_email
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(redact_text);
        let clean_signing = signing_key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|s| sanitize_key_reference(s, &mut self.warnings, "signing key"));
        let (ssh_key_path, ssh_key_exists) =
            match raw_ssh_key_path.map(str::trim).filter(|s| !s.is_empty()) {
                Some(raw) => match validate_ssh_key_path_ref(raw, &mut self.warnings) {
                    Some((validated, exists)) => (Some(validated), exists),
                    None => (None, false),
                },
                None => (None, false),
            };

        // Only emit profiles that carry at least one meaningful identity or SSH preference.
        if clean_author.is_none()
            && clean_email.is_none()
            && clean_signing.is_none()
            && ssh_key_path.is_none()
            && use_ssh_agent.is_none()
        {
            return;
        }

        let display_name = if clean_name.is_empty() {
            clean_author
                .clone()
                .or_else(|| clean_email.clone())
                .unwrap_or_else(|| format!("{source}-profile"))
        } else {
            clean_name
        };
        let identity_key: ProfileIdentityKey = (
            source.to_owned(),
            display_name.clone(),
            clean_author.clone(),
            clean_email.clone(),
            clean_signing.clone(),
            ssh_key_path.clone(),
            use_ssh_agent,
        );
        if !self.seen_profiles.insert(identity_key) {
            return;
        }
        let base_slug = profile_slug(source, &display_name, clean_email.as_deref());
        let unique_id = if self.used_profile_ids.insert(base_slug.clone()) {
            base_slug
        } else {
            let mut suffix = 2u32;
            loop {
                let candidate = format!("{base_slug}-{suffix}");
                if self.used_profile_ids.insert(candidate.clone()) {
                    break candidate;
                }
                suffix += 1;
            }
        };
        self.git_profiles.push(ImportedGitProfile {
            id: unique_id,
            name: display_name,
            author_name: clean_author,
            author_email: clean_email,
            signing_key: clean_signing,
            ssh_key_path,
            ssh_key_exists,
            use_ssh_agent,
            source: source.to_owned(),
        });
    }

    fn push_mcp(&mut self, name: &str, command: &str, args: Vec<String>, source: &str) {
        let name = redact_text(name.trim());
        let command = redact_text(command.trim());
        if name.is_empty() || command.is_empty() {
            return;
        }
        let clean_args: Vec<String> = args.into_iter().map(|a| redact_text(&a)).collect();
        if !self
            .seen_mcps
            .insert((source.to_owned(), name.clone(), command.clone()))
        {
            return;
        }
        self.mcp_servers.push(ImportedMcpEntry {
            name,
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
        let mut git_profiles = self.git_profiles;
        git_profiles.sort_by(|a, b| a.source.cmp(&b.source).then_with(|| a.name.cmp(&b.name)));
        let mut mcp_servers = self.mcp_servers;
        mcp_servers.sort_by(|a, b| a.source.cmp(&b.source).then_with(|| a.name.cmp(&b.name)));

        let detected_clients = KNOWN_CLIENTS
            .iter()
            .map(|(id, label, kind)| {
                let source_paths: Vec<String> = self
                    .client_sources
                    .get(*id)
                    .map(|set| set.iter().cloned().collect())
                    .unwrap_or_default();
                let repo_count = repositories.iter().filter(|r| r.source == *id).count();
                let profile_count = git_profiles.iter().filter(|p| p.source == *id).count();
                let mcp_count = mcp_servers.iter().filter(|m| m.source == *id).count();
                DetectedClientSummary {
                    id: (*id).to_owned(),
                    label: (*label).to_owned(),
                    kind: (*kind).to_owned(),
                    detected: !source_paths.is_empty()
                        || repo_count > 0
                        || profile_count > 0
                        || mcp_count > 0,
                    repo_count,
                    profile_count,
                    mcp_count,
                    source_paths,
                }
            })
            .collect();

        WorkspaceImportPreview {
            scanned_sources: self.scanned_sources.into_iter().collect(),
            detected_clients,
            repositories,
            git_profiles,
            mcp_servers,
            warnings: self.warnings,
        }
    }
}

fn redact_text(value: &str) -> String {
    crate::ledger::redact::text(value)
}

fn repo_kind_priority(kind: Option<&str>) -> u8 {
    match kind {
        Some("workspace") => 3,
        Some("bookmark") => 2,
        Some("recent") => 1,
        _ => 0,
    }
}

fn profile_slug(source: &str, name: &str, email: Option<&str>) -> String {
    let raw = match email {
        Some(em) if !em.is_empty() => format!("{source}-{name}-{em}"),
        _ => format!("{source}-{name}"),
    };
    let mut slug = String::with_capacity(raw.len().min(64));
    let mut prev_dash = false;
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            slug.push(lower);
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 64 {
            break;
        }
    }
    slug.trim_matches('-').to_owned()
}

fn sanitize_key_reference(raw: &str, warnings: &mut Vec<String>, label: &str) -> Option<String> {
    if raw.contains("-----BEGIN") || raw.contains('\n') || raw.contains('\r') {
        warnings.push(format!(
            "Refused inline key material in {label}; Waylode never stores private key contents"
        ));
        return None;
    }
    Some(redact_text(raw))
}

/// Validates an SSH key path reference without ever reading the file's
/// contents. Rejects inline PEM private keys or multi-line values.
pub(crate) fn validate_ssh_key_path_ref(
    raw: &str,
    warnings: &mut Vec<String>,
) -> Option<(String, bool)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("-----BEGIN")
        || trimmed.contains("PRIVATE KEY")
        || trimmed.contains('\n')
        || trimmed.contains('\r')
    {
        warnings.push(
            "Refused inline SSH private key content; Waylode stores only validated key file path references".to_owned(),
        );
        return None;
    }
    let expanded = if let Some(rest) = trimmed.strip_prefix("~/") {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(|h| PathBuf::from(h).join(rest))
            .unwrap_or_else(|| PathBuf::from(trimmed))
    } else {
        PathBuf::from(trimmed)
    };
    let exists = std::fs::symlink_metadata(&expanded)
        .map(|m| m.file_type().is_file())
        .unwrap_or(false);
    let redacted = redact_text(&expanded.to_string_lossy());
    Some((redacted, exists))
}

/// Symlink-refusing, size-bounded read-only byte reader for external configs.
pub(crate) fn read_bounded_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let sym_meta =
        std::fs::symlink_metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
    if sym_meta.file_type().is_symlink() {
        return Err(format!(
            "Refusing symlink during import scan: {}",
            path.display()
        ));
    }
    if !sym_meta.file_type().is_file() {
        return Err(format!(
            "Refusing non-regular file during import scan: {}",
            path.display()
        ));
    }
    if sym_meta.len() > MAX_IMPORT_FILE_BYTES {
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

/// Symlink-refusing, size-bounded read-only UTF-8 file reader for external configs.
pub(crate) fn read_bounded(path: &Path) -> Result<String, String> {
    let bytes = read_bounded_bytes(path)?;
    String::from_utf8(bytes).map_err(|e| format!("read {}: invalid UTF-8 ({e})", path.display()))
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
    } else if name.ends_with(".plist") {
        let lower = path.to_string_lossy().to_ascii_lowercase();
        if lower.contains("fork") {
            scan_fork_plist(path, acc);
        } else {
            scan_tower_plist(path, acc);
        }
    } else if name.ends_with(".yml") || name.ends_with(".yaml") {
        scan_lazygit_yaml(path, acc);
    } else if name.ends_with(".sublime_session") || name.ends_with(".sublime-settings") {
        scan_sublime_merge_file(path, acc);
    } else if name.ends_with(".json") {
        // Prefer recognized MCP filenames or JSON structure (`mcpServers`) so an
        // unrelated ancestor directory containing "github", "fork", or "gitkraken"
        // cannot hijack a valid MCP config import.
        let lower = path.to_string_lossy().to_ascii_lowercase();
        let mcp_source = if lower.contains("cursor") {
            "cursor"
        } else {
            "claude_code"
        };
        let is_mcp_file = name == "mcp.json"
            || name == ".mcp.json"
            || read_bounded(path)
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&strip_jsonc(&t)).ok())
                .and_then(|v| v.get("mcpServers").and_then(Value::as_object).map(|_| ()))
                .is_some();
        if is_mcp_file {
            scan_mcp_json_file(path, mcp_source, acc);
        } else if lower.contains("fork") {
            scan_fork_json(path, acc);
        } else if lower.contains("github") {
            scan_github_desktop_json(path, acc);
        } else if lower.contains("gitkraken") {
            scan_gitkraken_config(path, None, acc);
        } else {
            scan_mcp_json_file(path, mcp_source, acc);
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
    if storage_json.exists() || std::fs::symlink_metadata(&storage_json).is_ok() {
        acc.record_client_source(source, &storage_json);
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
                if !ws_json.exists() && std::fs::symlink_metadata(&ws_json).is_err() {
                    continue;
                }
                acc.record_client_source(source, &ws_json);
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
                acc.push_resolved_repo_with_kind(
                    Path::new(&repo.path),
                    Some(&repo.name),
                    &repo.source,
                    repo.group.as_deref(),
                    repo.kind.as_deref(),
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
            kind: Some("workspace".to_owned()),
        });
    }
    Ok(out)
}

fn scan_mcp_json_file(path: &Path, source: &str, acc: &mut Accumulator) {
    acc.record_client_source(source, path);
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
    acc.record_client_source("claude_code", path);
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
        if root_cfg.exists() || std::fs::symlink_metadata(&root_cfg).is_ok() {
            scan_gitkraken_config(&root_cfg, Some("default"), acc);
        }
        let workspaces_dir = root.join("workspaces");
        if workspaces_dir.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&workspaces_dir) {
                for entry in entries.flatten().take(128) {
                    let p = entry.path();
                    if p.extension().and_then(|e| e.to_str()) == Some("json") {
                        scan_gitkraken_workspace_file(&p, acc);
                    }
                }
            }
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
                    if cfg.exists() || std::fs::symlink_metadata(&cfg).is_ok() {
                        let profile_group =
                            p.file_name().and_then(|n| n.to_str()).map(str::to_owned);
                        scan_gitkraken_config(&cfg, profile_group.as_deref(), acc);
                    }
                }
            }
        }
    }
}

fn scan_gitkraken_workspace_file(path: &Path, acc: &mut Accumulator) {
    acc.record_client_source("gitkraken", path);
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
    let fallback_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Workspace");
    extract_gitkraken_workspace_obj(&val, fallback_name, acc);
}

fn extract_gitkraken_workspace_obj(val: &Value, fallback_name: &str, acc: &mut Accumulator) {
    let ws_name = val
        .get("name")
        .or_else(|| val.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_name);
    for key in ["repos", "repositories", "repoPaths", "paths"] {
        if let Some(arr) = val.get(key).and_then(Value::as_array) {
            for item in arr {
                match item {
                    Value::String(s) => acc.push_repo_with_kind(
                        s,
                        None,
                        "gitkraken",
                        Some(ws_name),
                        Some("workspace"),
                    ),
                    Value::Object(obj) => {
                        let raw = obj
                            .get("path")
                            .or_else(|| obj.get("repoPath"))
                            .or_else(|| obj.get("localPath"))
                            .or_else(|| obj.get("root"))
                            .and_then(Value::as_str);
                        let name = obj.get("name").and_then(Value::as_str);
                        if let Some(raw) = raw {
                            acc.push_repo_with_kind(
                                raw,
                                name,
                                "gitkraken",
                                Some(ws_name),
                                Some("workspace"),
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn scan_gitkraken_config(path: &Path, default_group: Option<&str>, acc: &mut Accumulator) {
    acc.record_client_source("gitkraken", path);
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

    // 1. Recent / listed repositories
    for key in ["recentRepos", "repositories", "projects", "recentProjects"] {
        if let Some(arr) = val.get(key).and_then(Value::as_array) {
            for item in arr {
                match item {
                    Value::String(s) => {
                        acc.push_repo_with_kind(s, None, "gitkraken", profile_name, Some("recent"))
                    }
                    Value::Object(obj) => {
                        let raw = obj
                            .get("path")
                            .or_else(|| obj.get("repoPath"))
                            .or_else(|| obj.get("root"))
                            .and_then(Value::as_str);
                        let name = obj.get("name").and_then(Value::as_str);
                        if let Some(raw) = raw {
                            acc.push_repo_with_kind(
                                raw,
                                name,
                                "gitkraken",
                                profile_name,
                                Some("recent"),
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // 2. Workspaces (array or map of workspace definitions)
    for key in ["workspaces", "localWorkspaces"] {
        match val.get(key) {
            Some(Value::Array(arr)) => {
                for (idx, item) in arr.iter().enumerate() {
                    let fallback = format!("Workspace {}", idx + 1);
                    extract_gitkraken_workspace_obj(item, &fallback, acc);
                }
            }
            Some(Value::Object(map)) => {
                for (ws_key, item) in map {
                    extract_gitkraken_workspace_obj(item, ws_key, acc);
                }
            }
            _ => {}
        }
    }

    // 3. Bookmarks / favorites
    let default_bookmark_group = profile_name
        .map(|p| format!("{p} / Bookmarks"))
        .unwrap_or_else(|| "Bookmarks".to_owned());
    for key in ["bookmarks", "starredRepos", "favoriteRepos"] {
        if let Some(arr) = val.get(key).and_then(Value::as_array) {
            for item in arr {
                match item {
                    Value::String(s) => acc.push_repo_with_kind(
                        s,
                        None,
                        "gitkraken",
                        Some(&default_bookmark_group),
                        Some("bookmark"),
                    ),
                    Value::Object(obj) => {
                        let raw = obj
                            .get("path")
                            .or_else(|| obj.get("repoPath"))
                            .or_else(|| obj.get("root"))
                            .and_then(Value::as_str);
                        let name = obj.get("name").and_then(Value::as_str);
                        let group = obj
                            .get("group")
                            .or_else(|| obj.get("folder"))
                            .and_then(Value::as_str)
                            .unwrap_or(&default_bookmark_group);
                        if let Some(raw) = raw {
                            acc.push_repo_with_kind(
                                raw,
                                name,
                                "gitkraken",
                                Some(group),
                                Some("bookmark"),
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // 4. Per-profile Git author identity & SSH key path / agent preferences
    let author_name = val
        .get("userName")
        .or_else(|| val.pointer("/git/user/name"))
        .or_else(|| val.pointer("/git/author/name"))
        .or_else(|| val.pointer("/author/name"))
        .or_else(|| val.pointer("/user/name"))
        .and_then(Value::as_str);
    let author_email = val
        .get("userEmail")
        .or_else(|| val.pointer("/git/user/email"))
        .or_else(|| val.pointer("/git/author/email"))
        .or_else(|| val.pointer("/author/email"))
        .or_else(|| val.pointer("/user/email"))
        .and_then(Value::as_str);
    let signing_key = val
        .get("signingKey")
        .or_else(|| val.pointer("/gpg/signingKey"))
        .or_else(|| val.pointer("/git/user/signingkey"))
        .or_else(|| val.pointer("/git/signingKey"))
        .and_then(Value::as_str);
    let ssh_key_path = val
        .pointer("/ssh/privateKeyPath")
        .or_else(|| val.pointer("/ssh/publicKeyPath"))
        .or_else(|| val.pointer("/ssh/keyPath"))
        .or_else(|| val.get("sshPrivateKey"))
        .or_else(|| val.get("sshPublicKey"))
        .and_then(Value::as_str);
    let use_ssh_agent = val
        .pointer("/ssh/useLocalAgent")
        .or_else(|| val.pointer("/ssh/useAgent"))
        .or_else(|| val.get("useLocalSshAgent"))
        .and_then(Value::as_bool);

    acc.push_profile(
        profile_name.unwrap_or("GitKraken Profile"),
        author_name,
        author_email,
        signing_key,
        ssh_key_path,
        use_ssh_agent,
        "gitkraken",
    );
}

// ---------------------------------------------------------------------------
// Tower (XML plist + JSON fallback)
// ---------------------------------------------------------------------------

fn scan_tower(home: &Path, appdata: Option<&Path>, acc: &mut Accumulator) {
    let mut dirs = vec![
        home.join("Library/Application Support/com.fournova.Tower3"),
        home.join("Library/Application Support/com.fournova.Tower2"),
        home.join("Library/Application Support/Tower"),
        home.join(".config/Tower"),
    ];
    if let Some(ad) = appdata {
        dirs.push(ad.join("fournova/Tower"));
        dirs.push(ad.join("Tower"));
    }
    for dir in dirs {
        for plist_name in [
            "bookmarks-v2.plist",
            "bookmarks.plist",
            "git_users.plist",
            "profiles.plist",
            "preferences.plist",
        ] {
            let p = dir.join(plist_name);
            if p.exists() || std::fs::symlink_metadata(&p).is_ok() {
                scan_tower_plist(&p, acc);
            }
        }
        for json_name in ["bookmarks.json", "profiles.json"] {
            let p = dir.join(json_name);
            if p.exists() || std::fs::symlink_metadata(&p).is_ok() {
                scan_tower_json(&p, acc);
            }
        }
    }
}

fn scan_tower_plist(path: &Path, acc: &mut Accumulator) {
    acc.record_client_source("tower", path);
    let bytes = match read_bounded_bytes(path) {
        Ok(b) => b,
        Err(e) => {
            acc.warnings.push(e);
            return;
        }
    };
    if bytes.starts_with(b"bplist") {
        acc.warnings.push(format!(
            "Skipping binary plist {} (only XML plists are supported read-only)",
            path.display()
        ));
        return;
    }
    let text = match String::from_utf8(bytes) {
        Ok(t) => t,
        Err(e) => {
            acc.warnings.push(format!(
                "Could not decode Tower plist {} as UTF-8: {e}",
                path.display()
            ));
            return;
        }
    };
    let val = match parse_xml_plist(&text) {
        Ok(v) => v,
        Err(e) => {
            acc.warnings.push(format!(
                "Could not parse Tower plist {}: {e}",
                path.display()
            ));
            return;
        }
    };
    extract_tower_plist_value(&val, None, acc);
}

fn extract_tower_plist_value(val: &PlistValue, group: Option<&str>, acc: &mut Accumulator) {
    match val {
        PlistValue::Dict(map) => {
            let name = map.get("name").and_then(PlistValue::as_str);
            // Bookmark folder / group node
            if let Some(children) = map.get("children").and_then(PlistValue::as_array) {
                let next_group = name.or(group);
                for child in children {
                    extract_tower_plist_value(child, next_group, acc);
                }
            }
            // Repository entry (`fileURL`, `path`, `repositoryPath`)
            if let Some(raw_path) = map
                .get("fileURL")
                .or_else(|| map.get("path"))
                .or_else(|| map.get("repositoryPath"))
                .and_then(PlistValue::as_str)
            {
                acc.push_repo_with_kind(raw_path, name, "tower", group, Some("bookmark"));
            }
            // Git user profile entry
            let email = map.get("email").and_then(PlistValue::as_str);
            let author = map
                .get("userName")
                .or_else(|| map.get("authorName"))
                .and_then(PlistValue::as_str)
                .or_else(|| if email.is_some() { name } else { None });
            let signing_key = map
                .get("gpgKey")
                .or_else(|| map.get("signingKey"))
                .and_then(PlistValue::as_str);
            let ssh_key = map
                .get("sshKeyPath")
                .or_else(|| map.get("privateKeyPath"))
                .and_then(PlistValue::as_str);
            let use_agent = map.get("useSSHAgent").and_then(PlistValue::as_bool);
            if email.is_some() || ssh_key.is_some() || use_agent.is_some() {
                acc.push_profile(
                    name.or(author).unwrap_or("Tower Profile"),
                    author,
                    email,
                    signing_key,
                    ssh_key,
                    use_agent,
                    "tower",
                );
            }
            // Recurse into nested collections (`profiles`, `users`, `bookmarks`, `repositories`)
            for key in ["profiles", "users", "bookmarks", "repositories"] {
                if let Some(nested) = map.get(key) {
                    extract_tower_plist_value(nested, group, acc);
                }
            }
        }
        PlistValue::Array(items) => {
            for item in items {
                extract_tower_plist_value(item, group, acc);
            }
        }
        _ => {}
    }
}

fn scan_tower_json(path: &Path, acc: &mut Accumulator) {
    acc.record_client_source("tower", path);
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
    extract_generic_repo_tree(&val, "tower", None, acc);
    extract_generic_profiles(&val, "tower", acc);
}

// ---------------------------------------------------------------------------
// Fork (repositories.json + accounts/settings + optional plist)
// ---------------------------------------------------------------------------

fn scan_fork(home: &Path, appdata: Option<&Path>, acc: &mut Accumulator) {
    let mut dirs = vec![
        home.join("Library/Application Support/com.DanPristupov.Fork"),
        home.join(".config/Fork"),
    ];
    if let Some(ad) = appdata {
        dirs.push(ad.join("Fork"));
    }
    if let Some(local_ad) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        dirs.push(local_ad.join("Fork"));
    }
    for dir in dirs {
        for json_name in ["repositories.json", "settings.json", "accounts.json"] {
            let p = dir.join(json_name);
            if p.exists() || std::fs::symlink_metadata(&p).is_ok() {
                scan_fork_json(&p, acc);
            }
        }
    }
    let plist = home.join("Library/Preferences/com.DanPristupov.Fork.plist");
    if plist.exists() || std::fs::symlink_metadata(&plist).is_ok() {
        scan_fork_plist(&plist, acc);
    }
}

fn scan_fork_json(path: &Path, acc: &mut Accumulator) {
    acc.record_client_source("fork", path);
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
    extract_generic_repo_tree(&val, "fork", None, acc);
    extract_generic_profiles(&val, "fork", acc);
}

fn scan_fork_plist(path: &Path, acc: &mut Accumulator) {
    acc.record_client_source("fork", path);
    let bytes = match read_bounded_bytes(path) {
        Ok(b) => b,
        Err(e) => {
            acc.warnings.push(e);
            return;
        }
    };
    if bytes.starts_with(b"bplist") {
        acc.warnings.push(format!(
            "Skipping binary plist {} (only XML plists are supported read-only)",
            path.display()
        ));
        return;
    }
    let text = match String::from_utf8(bytes) {
        Ok(t) => t,
        Err(e) => {
            acc.warnings.push(format!(
                "Could not decode Fork plist {} as UTF-8: {e}",
                path.display()
            ));
            return;
        }
    };
    let val = match parse_xml_plist(&text) {
        Ok(v) => v,
        Err(e) => {
            acc.warnings.push(format!(
                "Could not parse Fork plist {}: {e}",
                path.display()
            ));
            return;
        }
    };
    if let PlistValue::Dict(map) = &val {
        if let Some(PlistValue::Array(repos)) = map.get("recentRepositories") {
            for item in repos {
                if let Some(s) = item.as_str() {
                    acc.push_repo_with_kind(s, None, "fork", None, Some("recent"));
                }
            }
        }
        let author = map.get("gitUserName").and_then(PlistValue::as_str);
        let email = map.get("gitUserEmail").and_then(PlistValue::as_str);
        if author.is_some() || email.is_some() {
            acc.push_profile("Fork Default", author, email, None, None, None, "fork");
        }
    }
}

// ---------------------------------------------------------------------------
// Sublime Merge (Session.sublime_session + Preferences.sublime-settings)
// ---------------------------------------------------------------------------

fn scan_sublime_merge(home: &Path, appdata: Option<&Path>, acc: &mut Accumulator) {
    let mut roots = vec![
        home.join("Library/Application Support/Sublime Merge"),
        home.join(".config/sublime-merge"),
    ];
    if let Some(ad) = appdata {
        roots.push(ad.join("Sublime Merge"));
    }
    for root in roots {
        for rel in [
            "Local/Session.sublime_session",
            "Packages/User/Preferences.sublime-settings",
        ] {
            let p = root.join(rel);
            if p.exists() || std::fs::symlink_metadata(&p).is_ok() {
                scan_sublime_merge_file(&p, acc);
            }
        }
    }
}

fn scan_sublime_merge_file(path: &Path, acc: &mut Accumulator) {
    acc.record_client_source("sublime_merge", path);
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
    for key in ["recent_repositories", "repositories", "bookmarks"] {
        let kind = if key == "bookmarks" {
            Some("bookmark")
        } else {
            Some("recent")
        };
        if let Some(arr) = val.get(key).and_then(Value::as_array) {
            for item in arr {
                match item {
                    Value::String(s) => {
                        acc.push_repo_with_kind(s, None, "sublime_merge", None, kind)
                    }
                    Value::Object(obj) => {
                        if let Some(raw) = obj
                            .get("path")
                            .or_else(|| obj.get("repository_path"))
                            .and_then(Value::as_str)
                        {
                            let name = obj.get("name").and_then(Value::as_str);
                            let group = obj.get("group").and_then(Value::as_str);
                            acc.push_repo_with_kind(raw, name, "sublime_merge", group, kind);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    if let Some(windows) = val.get("windows").and_then(Value::as_array) {
        for (idx, win) in windows.iter().enumerate() {
            let ws_label = win
                .get("workspace_name")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Window {}", idx + 1));
            if let Some(tabs) = win.get("tabs").and_then(Value::as_array) {
                for tab in tabs {
                    if let Some(raw) = tab
                        .get("repository_path")
                        .or_else(|| tab.get("path"))
                        .and_then(Value::as_str)
                    {
                        acc.push_repo_with_kind(
                            raw,
                            None,
                            "sublime_merge",
                            Some(&ws_label),
                            Some("workspace"),
                        );
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// GitHub Desktop (repositories.json / config.json + IndexedDB warning)
// ---------------------------------------------------------------------------

fn scan_github_desktop(home: &Path, appdata: Option<&Path>, acc: &mut Accumulator) {
    let mut dirs = vec![
        home.join("Library/Application Support/GitHub Desktop"),
        home.join(".config/GitHub Desktop"),
        home.join(".config/github-desktop"),
    ];
    if let Some(ad) = appdata {
        dirs.push(ad.join("GitHub Desktop"));
    }
    for dir in dirs {
        let mut found_json = false;
        for json_name in ["repositories.json", "config.json", "settings.json"] {
            let p = dir.join(json_name);
            if p.exists() || std::fs::symlink_metadata(&p).is_ok() {
                found_json = true;
                scan_github_desktop_json(&p, acc);
            }
        }
        let indexed_db = dir.join("IndexedDB");
        if !found_json && indexed_db.is_dir() {
            acc.record_client_source("github_desktop", &indexed_db);
            acc.warnings.push(format!(
                "GitHub Desktop IndexedDB detected at {} (binary IndexedDB is not parsed read-only; export repositories.json or choose a custom path)",
                indexed_db.display()
            ));
        }
    }
}

fn scan_github_desktop_json(path: &Path, acc: &mut Accumulator) {
    acc.record_client_source("github_desktop", path);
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
    extract_generic_repo_tree(&val, "github_desktop", None, acc);
    extract_generic_profiles(&val, "github_desktop", acc);
}

// ---------------------------------------------------------------------------
// lazygit (bounded std-only YAML parser for state.yml + config.yml)
// ---------------------------------------------------------------------------

fn scan_lazygit(home: &Path, appdata: Option<&Path>, acc: &mut Accumulator) {
    let mut dirs = vec![
        home.join("Library/Application Support/lazygit"),
        home.join(".config/lazygit"),
    ];
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from) {
        let xdg_lg = xdg.join("lazygit");
        if !dirs.contains(&xdg_lg) {
            dirs.push(xdg_lg);
        }
    }
    if let Some(ad) = appdata {
        dirs.push(ad.join("lazygit"));
    }
    for dir in dirs {
        for file_name in ["state.yml", "config.yml"] {
            let p = dir.join(file_name);
            if p.exists() || std::fs::symlink_metadata(&p).is_ok() {
                scan_lazygit_yaml(&p, acc);
            }
        }
    }
}

fn scan_lazygit_yaml(path: &Path, acc: &mut Accumulator) {
    acc.record_client_source("lazygit", path);
    let text = match read_bounded(path) {
        Ok(t) => t,
        Err(e) => {
            acc.warnings.push(e);
            return;
        }
    };
    let parsed = parse_lazygit_yaml(&text);
    for repo in parsed.recent_repos {
        acc.push_repo_with_kind(&repo, None, "lazygit", Some("lazygit"), Some("recent"));
    }
    if parsed.author_name.is_some()
        || parsed.author_email.is_some()
        || parsed.ssh_key_path.is_some()
    {
        acc.push_profile(
            "lazygit",
            parsed.author_name.as_deref(),
            parsed.author_email.as_deref(),
            None,
            parsed.ssh_key_path.as_deref(),
            None,
            "lazygit",
        );
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct LazygitYamlSummary {
    pub recent_repos: Vec<String>,
    pub author_name: Option<String>,
    pub author_email: Option<String>,
    pub ssh_key_path: Option<String>,
}

/// Bounded standard-library YAML reader for lazygit's `state.yml` (`recentrepos`)
/// and `config.yml`. Avoids adding any external YAML crate.
pub fn parse_lazygit_yaml(text: &str) -> LazygitYamlSummary {
    let mut out = LazygitYamlSummary::default();
    let mut in_recent_repos = false;
    let mut recent_indent: Option<usize> = None;

    for raw_line in text.lines().take(16_384) {
        let stripped = strip_yaml_comment(raw_line);
        let trimmed = stripped.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = raw_line
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .count();

        if in_recent_repos {
            if let Some(item) = trimmed.strip_prefix("- ") {
                if recent_indent.is_none() || Some(indent) >= recent_indent {
                    recent_indent.get_or_insert(indent);
                    let unquoted = unquote_yaml_scalar(item.trim());
                    if !unquoted.is_empty() {
                        out.recent_repos.push(unquoted);
                    }
                    continue;
                }
            } else if recent_indent.is_some_and(|ri| indent < ri) || !trimmed.starts_with('-') {
                in_recent_repos = false;
                recent_indent = None;
            }
        }

        if let Some((key, val)) = trimmed.split_once(':') {
            let key = key.trim();
            let val = val.trim();
            if key.eq_ignore_ascii_case("recentrepos") {
                if val.starts_with('[') && val.ends_with(']') {
                    for part in val[1..val.len() - 1].split(',') {
                        let s = unquote_yaml_scalar(part.trim());
                        if !s.is_empty() {
                            out.recent_repos.push(s);
                        }
                    }
                } else {
                    in_recent_repos = true;
                    recent_indent = None;
                }
            } else if !val.is_empty() {
                let scalar = unquote_yaml_scalar(val);
                match key {
                    "authorName" | "userName" => out.author_name = Some(scalar),
                    "authorEmail" | "userEmail" => out.author_email = Some(scalar),
                    "sshKeyPath" => out.ssh_key_path = Some(scalar),
                    _ => {}
                }
            }
        }
    }

    out
}

fn strip_yaml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut prev_space = true;
    for (idx, ch) in line.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double && prev_space => return &line[..idx],
            _ => {}
        }
        prev_space = ch.is_whitespace();
    }
    line
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        serde_json::from_str::<String>(s).unwrap_or_else(|_| s[1..s.len() - 1].to_owned())
    } else if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        s[1..s.len() - 1].replace("''", "'")
    } else {
        s.to_owned()
    }
}

// ---------------------------------------------------------------------------
// Generic JSON tree helpers for Fork / Tower / GitHub Desktop
// ---------------------------------------------------------------------------

fn extract_generic_repo_tree(
    val: &Value,
    source: &str,
    group: Option<&str>,
    acc: &mut Accumulator,
) {
    match val {
        Value::Array(arr) => {
            for item in arr {
                extract_generic_repo_tree(item, source, group, acc);
            }
        }
        Value::Object(obj) => {
            let name = obj
                .get("name")
                .or_else(|| obj.get("title"))
                .and_then(Value::as_str);
            if let Some(raw) = obj
                .get("path")
                .or_else(|| obj.get("repoPath"))
                .or_else(|| obj.get("localPath"))
                .or_else(|| obj.get("workingDirectory"))
                .and_then(Value::as_str)
            {
                let item_group = obj
                    .get("group")
                    .or_else(|| obj.get("category"))
                    .or_else(|| obj.get("folder"))
                    .and_then(Value::as_str)
                    .or(group);
                acc.push_repo_with_kind(raw, name, source, item_group, Some("bookmark"));
            }
            for child_key in ["children", "repositories", "repos", "bookmarks", "items"] {
                if let Some(child) = obj.get(child_key) {
                    let next_group = if child_key == "children" {
                        name.or(group)
                    } else {
                        group
                    };
                    extract_generic_repo_tree(child, source, next_group, acc);
                }
            }
        }
        Value::String(s)
            if s.starts_with('/')
                || s.starts_with("file://")
                || (s.len() > 2 && s.as_bytes()[1] == b':') =>
        {
            acc.push_repo(s, None, source, group);
        }
        _ => {}
    }
}

fn extract_generic_profiles(val: &Value, source: &str, acc: &mut Accumulator) {
    if let Some(arr) = val
        .get("profiles")
        .or_else(|| val.get("accounts"))
        .or_else(|| val.get("users"))
        .and_then(Value::as_array)
    {
        for item in arr {
            if let Some(obj) = item.as_object() {
                let name = obj
                    .get("name")
                    .or_else(|| obj.get("profileName"))
                    .or_else(|| obj.get("login"))
                    .and_then(Value::as_str)
                    .unwrap_or(source);
                let author = obj
                    .get("userName")
                    .or_else(|| obj.get("authorName"))
                    .or_else(|| obj.get("fullName"))
                    .or_else(|| obj.get("name"))
                    .and_then(Value::as_str);
                let email = obj
                    .get("email")
                    .or_else(|| obj.get("userEmail"))
                    .or_else(|| obj.get("authorEmail"))
                    .and_then(Value::as_str);
                let signing = obj
                    .get("signingKey")
                    .or_else(|| obj.get("gpgKey"))
                    .and_then(Value::as_str);
                let ssh_key = obj
                    .get("sshKeyPath")
                    .or_else(|| obj.get("privateKeyPath"))
                    .and_then(Value::as_str);
                let use_agent = obj.get("useSshAgent").and_then(Value::as_bool);
                acc.push_profile(name, author, email, signing, ssh_key, use_agent, source);
            }
        }
    }
    if let Some(obj) = val.as_object() {
        let author = obj
            .get("gitUserName")
            .or_else(|| obj.get("userName"))
            .and_then(Value::as_str);
        let email = obj
            .get("gitUserEmail")
            .or_else(|| obj.get("userEmail"))
            .and_then(Value::as_str);
        if author.is_some() || email.is_some() {
            acc.push_profile(source, author, email, None, None, None, source);
        }
    }
}

// ---------------------------------------------------------------------------
// Bounded standard-library XML plist parser (zero new crates)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlistValue {
    Dict(BTreeMap<String, PlistValue>),
    Array(Vec<PlistValue>),
    String(String),
    Integer(i64),
    Bool(bool),
}

impl PlistValue {
    fn as_str(&self) -> Option<&str> {
        match self {
            PlistValue::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[PlistValue]> {
        match self {
            PlistValue::Array(a) => Some(a.as_slice()),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            PlistValue::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

/// Parses an XML Apple `.plist` document using a bounded, standard-library
/// recursive descent parser.
pub fn parse_xml_plist(input: &str) -> Result<PlistValue, String> {
    let mut parser = XmlPlistParser {
        src: input,
        pos: 0,
        nodes: 0,
    };
    parser.skip_prolog();
    parser.parse_value(0)
}

struct XmlPlistParser<'a> {
    src: &'a str,
    pos: usize,
    nodes: usize,
}

impl<'a> XmlPlistParser<'a> {
    fn remaining(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_ws(&mut self) {
        while let Some(ch) = self.remaining().chars().next() {
            if ch.is_whitespace() {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }

    fn skip_prolog(&mut self) {
        loop {
            self.skip_ws();
            let rem = self.remaining();
            if rem.starts_with("<?") {
                if let Some(end) = rem.find("?>") {
                    self.pos += end + 2;
                    continue;
                }
            } else if rem.starts_with("<!--") {
                if let Some(end) = rem.find("-->") {
                    self.pos += end + 3;
                    continue;
                }
            } else if rem.starts_with("<!DOCTYPE") || rem.starts_with("<plist") {
                if let Some(end) = rem.find('>') {
                    self.pos += end + 1;
                    continue;
                }
            }
            break;
        }
    }

    fn bump_node(&mut self, depth: usize) -> Result<(), String> {
        if depth > MAX_XML_DEPTH {
            return Err("XML plist exceeds maximum nesting depth".to_owned());
        }
        self.nodes += 1;
        if self.nodes > MAX_XML_NODES {
            return Err("XML plist exceeds maximum node limit".to_owned());
        }
        Ok(())
    }

    fn read_tag(&mut self) -> Result<String, String> {
        self.skip_ws();
        while self.remaining().starts_with("<!--") {
            if let Some(end) = self.remaining().find("-->") {
                self.pos += end + 3;
                self.skip_ws();
            } else {
                return Err("unterminated XML comment".to_owned());
            }
        }
        if !self.remaining().starts_with('<') {
            return Err("expected '<' in XML plist".to_owned());
        }
        let Some(end) = self.remaining().find('>') else {
            return Err("unterminated XML tag".to_owned());
        };
        let tag = self.remaining()[1..end].trim().to_owned();
        self.pos += end + 1;
        Ok(tag)
    }

    fn read_text_until_close(&mut self, tag_name: &str) -> Result<String, String> {
        let close = format!("</{tag_name}>");
        let Some(end) = self.remaining().find(&close) else {
            return Err(format!("missing closing tag {close}"));
        };
        let raw = &self.remaining()[..end];
        self.pos += end + close.len();
        Ok(unescape_xml_entities(raw))
    }

    fn parse_value(&mut self, depth: usize) -> Result<PlistValue, String> {
        self.bump_node(depth)?;
        let tag = self.read_tag()?;
        let tag_name = tag
            .trim_end_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");
        let self_closing = tag.ends_with('/');

        match tag_name {
            "true" => Ok(PlistValue::Bool(true)),
            "false" => Ok(PlistValue::Bool(false)),
            "string" | "date" | "data" => {
                if self_closing {
                    Ok(PlistValue::String(String::new()))
                } else {
                    Ok(PlistValue::String(self.read_text_until_close(tag_name)?))
                }
            }
            "integer" => {
                if self_closing {
                    Ok(PlistValue::Integer(0))
                } else {
                    let s = self.read_text_until_close("integer")?;
                    Ok(PlistValue::Integer(s.trim().parse::<i64>().unwrap_or(0)))
                }
            }
            "real" => {
                if self_closing {
                    Ok(PlistValue::String(String::new()))
                } else {
                    Ok(PlistValue::String(self.read_text_until_close("real")?))
                }
            }
            "array" => {
                let mut items = Vec::new();
                if self_closing {
                    return Ok(PlistValue::Array(items));
                }
                loop {
                    self.skip_ws();
                    if self.remaining().starts_with("</array>") {
                        self.pos += "</array>".len();
                        break;
                    }
                    if self.remaining().is_empty() {
                        return Err("unterminated <array>".to_owned());
                    }
                    items.push(self.parse_value(depth + 1)?);
                }
                Ok(PlistValue::Array(items))
            }
            "dict" => {
                let mut map = BTreeMap::new();
                if self_closing {
                    return Ok(PlistValue::Dict(map));
                }
                loop {
                    self.skip_ws();
                    if self.remaining().starts_with("</dict>") {
                        self.pos += "</dict>".len();
                        break;
                    }
                    if self.remaining().is_empty() {
                        return Err("unterminated <dict>".to_owned());
                    }
                    let key_tag = self.read_tag()?;
                    if key_tag != "key" {
                        return Err(format!("expected <key> inside <dict>, got <{key_tag}>"));
                    }
                    let key = self.read_text_until_close("key")?;
                    let val = self.parse_value(depth + 1)?;
                    map.insert(key, val);
                }
                Ok(PlistValue::Dict(map))
            }
            other => Err(format!("unsupported XML plist tag <{other}>")),
        }
    }
}

fn unescape_xml_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn scan_codex_toml(path: &Path, acc: &mut Accumulator) {
    acc.record_client_source("codex", path);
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
}
