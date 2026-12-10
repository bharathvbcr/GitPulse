//! Declarative lifecycle hooks for GitPulse worktrees.
//!
//! Allows teams and workflows to configure lifecycle steps in `.gitpulse/hooks.toml`
//! (or `.gitpulse/hooks.json`):
//! - `post_create`: Run setup commands (e.g. `npm ci`, database seeding) in newly created worktrees.
//! - `pre_merge`: Run checks/tests prior to merging a worktree into main.
//! - `post_merge`: Run teardown/cleanup actions.
//!
//! # Security
//! The file lives in the working tree, so whoever can write the tree (a pulled
//! branch, a compromised agent) can write it. Three things stand between that
//! and a shell:
//! 1. **Consent.** Nothing runs until a person has approved the exact file
//!    content for this repository ([`approve_worktree_hooks`]); any change to
//!    the file is a different file and asks again. The approval stores the
//!    content itself and compares it byte for byte, so there is no digest to
//!    collide.
//! 2. **The command gate.** Every command is judged by the harness and
//!    recorded in the ledger before it runs, like a git line.
//! 3. **Repository trust and a deadline.** Untrusted checkouts refuse, and a
//!    hook that hangs is killed with its process tree.
//!
//! The only way to run a hook is [`run_repo_hooks`]; the loader and runner
//! below it are private so no caller can skip the three steps.

use crate::ipc_error::CommandError;
use crate::leak_scan::worktree_include::{
    scan_worktree_include, WorktreeIncludeScan, WORKTREE_INCLUDE_FILE,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, Mutex};

/// Largest hooks file read. The whole file is shown to the approver and kept
/// as the approval, so it is bounded.
const MAX_HOOKS_FILE_BYTES: u64 = 64 * 1024;

/// Largest `.worktreeinclude` file read or written through the in-app editor.
const MAX_WORKTREE_INCLUDE_BYTES: u64 = 256 * 1024;

/// Most commands one hook may list, and the longest one. A bound on what an
/// approver is asked to read in one sitting, not on legitimate setup scripts.
const MAX_HOOK_COMMANDS: usize = 32;
const MAX_HOOK_COMMAND_CHARS: usize = 4096;

/// Where approvals live, under the GitPulse configuration directory.
const APPROVAL_DIR: &str = "worktree-hook-approvals-v1";

/// Where untracked per-repository local hook overrides live.
const LOCAL_OVERRIDES_DIR: &str = "worktree-hook-local-v1";

/// Where per-worktree 10-port leases live.
const PORT_LEASES_DIR: &str = "worktree-port-leases-v1";
const PORT_LEASES_FILE: &str = "leases.json";
const PORT_BLOCK_BASE: u16 = 40_000;
const PORT_BLOCK_SIZE: u16 = 10;
const PORT_BLOCK_MAX: u16 = 59_990;

static PORT_LEASE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// Canonical OS key for the current host (`macos`, `linux`, or `windows`).
pub fn current_os_key() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

fn is_valid_os_key(key: &str) -> bool {
    matches!(key, "macos" | "linux" | "windows")
}

/// Optional per-OS command lists overriding the default phase lists.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HookPhaseOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_create: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_merge: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_merge: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_remove: Option<Vec<String>>,
}

/// A named custom Run action executable from the Worktrees panel.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeRunAction {
    pub id: String,
    pub label: String,
    pub command: String,
    #[serde(default)]
    pub os_overrides: BTreeMap<String, String>,
}

impl WorktreeRunAction {
    /// Returns the OS-specific command when configured and non-empty, else the default command.
    pub fn effective_command(&self, os_key: &str) -> &str {
        self.os_overrides
            .get(os_key)
            .map(String::as_str)
            .filter(|cmd| !cmd.trim().is_empty())
            .unwrap_or(self.command.as_str())
    }
}

/// Configuration read from `.gitpulse/hooks.toml` or `.gitpulse/hooks.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeHooksConfig {
    #[serde(default)]
    pub post_create: Vec<String>,
    #[serde(default)]
    pub pre_merge: Vec<String>,
    #[serde(default)]
    pub post_merge: Vec<String>,
    #[serde(default)]
    pub pre_remove: Vec<String>,
    #[serde(default)]
    pub run_actions: Vec<WorktreeRunAction>,
    #[serde(default)]
    pub os_overrides: BTreeMap<String, HookPhaseOverrides>,
}

impl WorktreeHooksConfig {
    fn default_commands(&self, hook_name: &str) -> Result<&[String], CommandError> {
        match hook_name {
            "post_create" => Ok(&self.post_create),
            "pre_merge" => Ok(&self.pre_merge),
            "post_merge" => Ok(&self.post_merge),
            "pre_remove" => Ok(&self.pre_remove),
            other => Err(format!("Unknown worktree hook '{other}'").into()),
        }
    }

    /// Resolves effective commands for `hook_name` on `os_key`, selecting the OS override
    /// list when present and falling back to the default phase list.
    pub fn effective_commands(
        &self,
        hook_name: &str,
        os_key: &str,
    ) -> Result<&[String], CommandError> {
        if let Some(overrides) = self.os_overrides.get(os_key) {
            let phase_override = match hook_name {
                "post_create" => overrides.post_create.as_deref(),
                "pre_merge" => overrides.pre_merge.as_deref(),
                "post_merge" => overrides.post_merge.as_deref(),
                "pre_remove" => overrides.pre_remove.as_deref(),
                other => return Err(format!("Unknown worktree hook '{other}'").into()),
            };
            if let Some(list) = phase_override {
                return Ok(list);
            }
        }
        self.default_commands(hook_name)
    }

    fn is_empty(&self) -> bool {
        self.post_create.is_empty()
            && self.pre_merge.is_empty()
            && self.post_merge.is_empty()
            && self.pre_remove.is_empty()
            && self.run_actions.is_empty()
            && self.os_overrides.is_empty()
    }
}

/// Allocated 10-port block for a single worktree (`port_start..=port_end`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreePortLease {
    pub port_start: u16,
    pub port_end: u16,
}

/// Draft hooks configuration returned by Conductor import or heuristic detection.
/// Never writes files or grants approval automatically.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeHooksImportDraft {
    pub source: String,
    pub config: WorktreeHooksConfig,
    pub notes: Vec<String>,
}

/// `.worktreeinclude` contents paired with its live secret-copy scan report.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct WorktreeIncludeDocument {
    pub present: bool,
    pub content: String,
    pub scan: WorktreeIncludeScan,
}

/// Result of executing a lifecycle hook.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HookExecutionResult {
    pub hook_name: String,
    pub command: String,
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
}

/// What [`run_repo_hooks`] did. `skipped` says why nothing ran when the file
/// lists commands for this hook that were not approved; it is never set when
/// there was nothing to run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookOutcome {
    pub results: Vec<HookExecutionResult>,
    pub skipped: Option<String>,
}

/// The hooks file as read once: its exact text and what it says. Everything
/// downstream (the approval check, the commands run) comes from this one read,
/// so a file swapped in between cannot be approved as one thing and run as
/// another.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LoadedHooks {
    /// Repository-relative name of the file that was read.
    file: &'static str,
    content: String,
    config: WorktreeHooksConfig,
}

/// A hooks file for the approval dialog: the text the person is approving and
/// whether it already is, plus any optional per-repository local overrides.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeHooksPreview {
    pub file: String,
    pub content: String,
    pub config: WorktreeHooksConfig,
    pub approved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_config: Option<WorktreeHooksConfig>,
}

fn validate_command_list(list: &[String], label: &str) -> Result<(), CommandError> {
    if list.len() > MAX_HOOK_COMMANDS
        || list
            .iter()
            .any(|c| c.chars().count() > MAX_HOOK_COMMAND_CHARS)
    {
        return Err(format!(
            "Invalid {label}: a hook lists more than {MAX_HOOK_COMMANDS} commands or a command over {MAX_HOOK_COMMAND_CHARS} characters"
        )
        .into());
    }
    Ok(())
}

fn validate_hooks_config(config: &WorktreeHooksConfig, label: &str) -> Result<(), CommandError> {
    for list in [
        &config.post_create,
        &config.pre_merge,
        &config.post_merge,
        &config.pre_remove,
    ] {
        validate_command_list(list, label)?;
    }
    for (os_key, overrides) in &config.os_overrides {
        if !is_valid_os_key(os_key) {
            return Err(format!(
                "Invalid {label}: unsupported OS override key '{os_key}' (expected macos, linux, or windows)"
            )
            .into());
        }
        for list in [
            overrides.post_create.as_deref(),
            overrides.pre_merge.as_deref(),
            overrides.post_merge.as_deref(),
            overrides.pre_remove.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            validate_command_list(list, label)?;
        }
    }
    if config.run_actions.len() > MAX_HOOK_COMMANDS {
        return Err(
            format!("Invalid {label}: more than {MAX_HOOK_COMMANDS} run_actions listed").into(),
        );
    }
    for action in &config.run_actions {
        if action.id.trim().is_empty() || action.label.trim().is_empty() {
            return Err(format!(
                "Invalid {label}: every run action requires a non-empty id and label"
            )
            .into());
        }
        if action.command.chars().count() > MAX_HOOK_COMMAND_CHARS {
            return Err(format!(
                "Invalid {label}: run action '{}' exceeds {MAX_HOOK_COMMAND_CHARS} characters",
                action.id
            )
            .into());
        }
        for (os_key, cmd) in &action.os_overrides {
            if !is_valid_os_key(os_key) {
                return Err(format!(
                    "Invalid {label}: run action '{}' has unsupported OS override key '{os_key}'",
                    action.id
                )
                .into());
            }
            if cmd.chars().count() > MAX_HOOK_COMMAND_CHARS {
                return Err(format!(
                    "Invalid {label}: run action '{}' OS override '{os_key}' exceeds {MAX_HOOK_COMMAND_CHARS} characters",
                    action.id
                )
                .into());
            }
        }
    }
    Ok(())
}

/// Reads `.gitpulse/hooks.json`, else `.gitpulse/hooks.toml`, from `repo_root`.
///
/// `Ok(None)` is "no hooks file". A file that cannot be read, is too large or
/// does not parse is an error: it used to fall through to the other format or
/// to no hooks, so a typo turned a team's pre-merge checks off without a word.
fn read_hooks_file(repo_root: &Path) -> Result<Option<LoadedHooks>, CommandError> {
    let dir = repo_root.join(".gitpulse");
    for (file, is_json) in [("hooks.json", true), ("hooks.toml", false)] {
        let path = dir.join(file);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("Cannot read .gitpulse/{file}: {e}").into()),
        };
        if !meta.is_file() {
            return Err(format!("Refusing .gitpulse/{file}: it is not a regular file").into());
        }
        if meta.len() > MAX_HOOKS_FILE_BYTES {
            return Err(format!(
                "Refusing .gitpulse/{file}: {} bytes is over the {MAX_HOOKS_FILE_BYTES} byte limit",
                meta.len()
            )
            .into());
        }
        let content =
            fs::read_to_string(&path).map_err(|e| format!("Cannot read .gitpulse/{file}: {e}"))?;
        let config = if is_json {
            parse_json_hooks(&content)
        } else {
            parse_simple_toml_hooks(&content)
        }
        .map_err(|e| e.wrap(|e| format!("Invalid .gitpulse/{file}: {e}")))?;
        let label = format!(".gitpulse/{file}");
        validate_hooks_config(&config, &label)?;
        return Ok(Some(LoadedHooks {
            file: if is_json {
                ".gitpulse/hooks.json"
            } else {
                ".gitpulse/hooks.toml"
            },
            content,
            config,
        }));
    }
    Ok(None)
}

/// Parses the JSON form: `{"worktree": {...}}` or the lists at the top level.
fn parse_json_hooks(content: &str) -> Result<WorktreeHooksConfig, CommandError> {
    let value: serde_json::Value = serde_json::from_str(content).map_err(|e| e.to_string())?;
    let object = value.as_object().ok_or("expected a JSON object")?;
    let body = match object.get("worktree") {
        Some(inner) => inner.clone(),
        None => value.clone(),
    };
    serde_json::from_value(body)
        .map_err(|e| e.to_string())
        .map_err(CommandError::from)
}

/// Lightweight parser for simple `[worktree]` TOML configs without needing external toml crate.
///
/// Accepts `key = "command"` and `key = ["one", "two"]` on one line, with
/// basic (`"..."`, `\"` and `\\` escapes) and literal (`'...'`) strings. A commas
/// inside a string belongs to the string. Anything else on a key it reads is
/// an error rather than a guess.
fn parse_simple_toml_hooks(content: &str) -> Result<WorktreeHooksConfig, CommandError> {
    let mut cfg = WorktreeHooksConfig::default();
    let mut current_section = "";

    for (index, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') || trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') && !trimmed.contains('=') {
            current_section = trimmed[1..trimmed.len() - 1].trim();
            continue;
        }
        if current_section != "worktree" && !current_section.is_empty() {
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            return Err(format!("line {}: expected key = value", index + 1).into());
        };
        let key = key.trim();
        if !matches!(
            key,
            "post_create" | "pre_merge" | "post_merge" | "pre_remove"
        ) {
            continue;
        }
        let items = parse_toml_strings(val.trim())
            .map_err(|e| e.wrap(|e| format!("line {}: {key}: {e}", index + 1)))?;
        match key {
            "post_create" => cfg.post_create = items,
            "pre_merge" => cfg.pre_merge = items,
            "post_merge" => cfg.post_merge = items,
            _ => cfg.pre_remove = items,
        }
    }

    Ok(cfg)
}

/// One quoted string or a one-line array of them.
fn parse_toml_strings(value: &str) -> Result<Vec<String>, CommandError> {
    let mut chars = value.chars().peekable();
    let array = chars.peek() == Some(&'[');
    if array {
        chars.next();
    }
    let mut items = Vec::new();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        match chars.peek().copied() {
            Some(']') if array => {
                chars.next();
                break;
            }
            Some(quote @ ('"' | '\'')) => {
                chars.next();
                let mut text = String::new();
                loop {
                    match chars.next() {
                        None => return Err("unterminated string".to_string().into()),
                        Some(c) if c == quote => break,
                        Some('\\') if quote == '"' => match chars.next() {
                            Some('"') => text.push('"'),
                            Some('\\') => text.push('\\'),
                            Some('n') => text.push('\n'),
                            Some('t') => text.push('\t'),
                            Some(other) => {
                                return Err(format!("unsupported escape \\{other}").into())
                            }
                            None => return Err("unterminated string".to_string().into()),
                        },
                        Some(c) => text.push(c),
                    }
                }
                items.push(text);
            }
            Some(other) => return Err(format!("expected a quoted string, found '{other}'").into()),
            None => {
                if array {
                    return Err("unterminated array (multi-line arrays are not supported)".into());
                }
                break;
            }
        }
        if !array {
            break;
        }
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        match chars.next() {
            Some(',') => {}
            Some(']') => break,
            None => return Err("unterminated array (multi-line arrays are not supported)".into()),
            Some(other) => return Err(format!("expected ',' or ']', found '{other}'").into()),
        }
    }
    let rest: String = chars.collect();
    let rest = rest.trim();
    if !rest.is_empty() && !rest.starts_with('#') {
        return Err(format!("unexpected text after the value: {rest}").into());
    }
    Ok(items.into_iter().filter(|s| !s.trim().is_empty()).collect())
}

// ---- consent ---------------------------------------------------------------

/// One approval: the repository (its common git directory, so every worktree
/// of it shares the answer) and the exact file approved.
#[derive(Debug, Serialize, Deserialize)]
struct Approval {
    repository: String,
    file: String,
    content: String,
}

fn approval_store() -> Result<PathBuf, CommandError> {
    #[cfg(test)]
    {
        Ok(crate::test_support::hermetic_config_dir().join(APPROVAL_DIR))
    }
    #[cfg(not(test))]
    {
        crate::tool_config::default_config_dir()
            .map(|dir| dir.join(APPROVAL_DIR))
            .ok_or_else(|| "Cannot resolve Waylode hook approval storage".to_string())
            .map_err(CommandError::from)
    }
}

/// The repository the approval is keyed to, and the record's file name in
/// `store`. Keyed by the common git directory so a linked worktree and the
/// main checkout agree.
fn approval_slot(store: &Path, repo_root: &Path) -> Result<(String, PathBuf), CommandError> {
    let (_, common) = crate::repository_trust::git_directories(repo_root)?;
    let repository = common.to_string_lossy().into_owned();
    let name = format!(
        "{:016x}.json",
        crate::ledger::ids::fnv1a64(repository.as_bytes())
    );
    Ok((repository, store.join(name)))
}

/// Whether `loaded` is exactly what was approved for this repository. Any
/// failure to read the record is "not approved": an unreadable approval never
/// reads as consent.
fn is_approved(store: &Path, repo_root: &Path, loaded: &LoadedHooks) -> Result<bool, CommandError> {
    let (repository, path) = approval_slot(store, repo_root)?;
    let Ok(text) = fs::read_to_string(&path) else {
        return Ok(false);
    };
    let Ok(approval) = serde_json::from_str::<Approval>(&text) else {
        return Ok(false);
    };
    Ok(approval.repository == repository
        && approval.file == loaded.file
        && approval.content == loaded.content)
}

fn local_overrides_store() -> Result<PathBuf, CommandError> {
    #[cfg(test)]
    {
        Ok(crate::test_support::hermetic_config_dir().join(LOCAL_OVERRIDES_DIR))
    }
    #[cfg(not(test))]
    {
        crate::tool_config::default_config_dir()
            .map(|dir| dir.join(LOCAL_OVERRIDES_DIR))
            .ok_or_else(|| "Cannot resolve Waylode local hook override storage".to_string())
            .map_err(CommandError::from)
    }
}

fn port_leases_store() -> Result<PathBuf, CommandError> {
    #[cfg(test)]
    {
        Ok(crate::test_support::hermetic_config_dir().join(PORT_LEASES_DIR))
    }
    #[cfg(not(test))]
    {
        crate::tool_config::default_config_dir()
            .map(|dir| dir.join(PORT_LEASES_DIR))
            .ok_or_else(|| "Cannot resolve Waylode worktree port lease storage".to_string())
            .map_err(CommandError::from)
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct LocalOverrideRecord {
    repository: String,
    config: WorktreeHooksConfig,
}

fn read_local_hooks_in(
    local_store: &Path,
    repo_root: &Path,
) -> Result<Option<WorktreeHooksConfig>, CommandError> {
    let (repository, path) = approval_slot(local_store, repo_root)?;
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Cannot read local worktree hooks: {e}").into()),
    };
    let record: LocalOverrideRecord = serde_json::from_str(&text)
        .map_err(|e| format!("Invalid local worktree hooks file: {e}"))?;
    if record.repository != repository {
        return Ok(None);
    }
    validate_hooks_config(&record.config, "local worktree hooks")?;
    if record.config.is_empty() {
        return Ok(None);
    }
    Ok(Some(record.config))
}

/// Shows the hooks file for the approval dialog. `None`: there is neither a
/// shared hooks file nor local overrides.
pub fn preview_worktree_hooks(
    repo_root: &Path,
) -> Result<Option<WorktreeHooksPreview>, CommandError> {
    preview_in(&approval_store()?, &local_overrides_store()?, repo_root)
}

fn preview_in(
    store: &Path,
    local_store: &Path,
    repo_root: &Path,
) -> Result<Option<WorktreeHooksPreview>, CommandError> {
    let local_config = read_local_hooks_in(local_store, repo_root)?;
    let Some(loaded) = read_hooks_file(repo_root)? else {
        return Ok(local_config.map(|local| WorktreeHooksPreview {
            file: String::new(),
            content: String::new(),
            config: WorktreeHooksConfig::default(),
            approved: true,
            local_config: Some(local),
        }));
    };
    let approved = is_approved(store, repo_root, &loaded)?;
    Ok(Some(WorktreeHooksPreview {
        file: loaded.file.to_string(),
        content: loaded.content,
        config: loaded.config,
        approved,
        local_config,
    }))
}

/// Writes `.gitpulse/hooks.json` in `repo_root` without granting approval.
/// The caller must display the exact saved text and call [`approve_worktree_hooks`].
pub fn save_worktree_hooks(
    repo_root: &Path,
    config: WorktreeHooksConfig,
) -> Result<WorktreeHooksPreview, CommandError> {
    save_worktree_hooks_in(
        &approval_store()?,
        &local_overrides_store()?,
        repo_root,
        config,
    )
}

fn save_worktree_hooks_in(
    store: &Path,
    local_store: &Path,
    repo_root: &Path,
    config: WorktreeHooksConfig,
) -> Result<WorktreeHooksPreview, CommandError> {
    crate::repository_trust::require(repo_root)?;
    validate_hooks_config(&config, ".gitpulse/hooks.json")?;
    #[derive(Serialize)]
    struct Envelope<'a> {
        worktree: &'a WorktreeHooksConfig,
    }
    let mut rendered = serde_json::to_string_pretty(&Envelope { worktree: &config })
        .map_err(|e| format!("Cannot serialize .gitpulse/hooks.json: {e}"))?;
    rendered.push('\n');
    if (rendered.len() as u64) > MAX_HOOKS_FILE_BYTES {
        return Err(format!(
            "Refusing .gitpulse/hooks.json: {} bytes exceeds the {MAX_HOOKS_FILE_BYTES} byte limit",
            rendered.len()
        )
        .into());
    }
    let dir = repo_root.join(".gitpulse");
    if let Ok(meta) = fs::symlink_metadata(&dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err("Refusing .gitpulse: path is a symlink or not a directory"
                .to_string()
                .into());
        }
    } else {
        fs::create_dir_all(&dir).map_err(|e| format!("Cannot create .gitpulse directory: {e}"))?;
    }
    let target = dir.join("hooks.json");
    if let Ok(meta) = fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(
                "Refusing .gitpulse/hooks.json: target is not a regular file"
                    .to_string()
                    .into(),
            );
        }
    }
    let staged = dir.join("hooks.json.tmp");
    fs::write(&staged, &rendered).map_err(|e| format!("Cannot write .gitpulse/hooks.json: {e}"))?;
    fs::rename(&staged, &target).map_err(|e| format!("Cannot save .gitpulse/hooks.json: {e}"))?;
    preview_in(store, local_store, repo_root)?
        .ok_or_else(|| "Saved .gitpulse/hooks.json could not be read back".into())
}

/// Saves untracked per-repository local hook overrides under Waylode's config directory.
/// Never touches the repository working tree or Git status.
pub fn save_local_worktree_hooks(
    repo_root: &Path,
    config: WorktreeHooksConfig,
) -> Result<WorktreeHooksConfig, CommandError> {
    save_local_worktree_hooks_in(&local_overrides_store()?, repo_root, config)
}

fn save_local_worktree_hooks_in(
    local_store: &Path,
    repo_root: &Path,
    config: WorktreeHooksConfig,
) -> Result<WorktreeHooksConfig, CommandError> {
    crate::repository_trust::require(repo_root)?;
    validate_hooks_config(&config, "local worktree hooks")?;
    let (repository, path) = approval_slot(local_store, repo_root)?;
    if config.is_empty() {
        let _ = fs::remove_file(&path);
        return Ok(config);
    }
    fs::create_dir_all(local_store)
        .map_err(|e| format!("Cannot create local hook override storage: {e}"))?;
    let payload = serde_json::to_string_pretty(&LocalOverrideRecord {
        repository,
        config: config.clone(),
    })
    .map_err(|e| e.to_string())?;
    let staged = path.with_extension("json.tmp");
    fs::write(&staged, payload).map_err(|e| format!("Cannot write local worktree hooks: {e}"))?;
    fs::rename(&staged, &path).map_err(|e| format!("Cannot save local worktree hooks: {e}"))?;
    Ok(config)
}

/// Records consent to the hooks file whose text is `shown`, the text the
/// person was looking at. The file is read again and must still be exactly
/// that, or nothing is recorded: approving what was on screen, not whatever is
/// on disk a moment later.
pub fn approve_worktree_hooks(repo_root: &Path, shown: &str) -> Result<(), CommandError> {
    approve_in(&approval_store()?, repo_root, shown)
}

fn approve_in(store: &Path, repo_root: &Path, shown: &str) -> Result<(), CommandError> {
    crate::repository_trust::require(repo_root)?;
    let loaded = read_hooks_file(repo_root)?
        .ok_or("This repository has no .gitpulse/hooks file to approve")?;
    if loaded.content != shown {
        return Err(
            "The hooks file changed after it was shown; review the new content and approve again"
                .to_string()
                .into(),
        );
    }
    let (repository, path) = approval_slot(store, repo_root)?;
    fs::create_dir_all(store).map_err(|e| format!("Cannot create hook approval storage: {e}"))?;
    let record = serde_json::to_string(&Approval {
        repository,
        file: loaded.file.to_string(),
        content: loaded.content,
    })
    .map_err(|e| e.to_string())?;
    let staged = path.with_extension("json.tmp");
    fs::write(&staged, record).map_err(|e| format!("Cannot record hook approval: {e}"))?;
    fs::rename(&staged, &path)
        .map_err(|e| format!("Cannot record hook approval: {e}"))
        .map_err(CommandError::from)
}

// ---- port lease allocator & environment ------------------------------------

#[derive(Debug, Default, Serialize, Deserialize)]
struct PortLeaseTable {
    leases: BTreeMap<String, WorktreePortLease>,
}

fn normalize_lease_key(worktree_path: &Path) -> String {
    let resolved = fs::canonicalize(worktree_path).unwrap_or_else(|_| worktree_path.to_path_buf());
    crate::engine::process::plain_path_text(&resolved.to_string_lossy())
}

fn read_lease_table(store_dir: &Path) -> PortLeaseTable {
    let path = store_dir.join(PORT_LEASES_FILE);
    fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<PortLeaseTable>(&text).ok())
        .unwrap_or_default()
}

fn write_lease_table(store_dir: &Path, table: &PortLeaseTable) {
    if fs::create_dir_all(store_dir).is_err() {
        return;
    }
    let path = store_dir.join(PORT_LEASES_FILE);
    let staged = store_dir.join("leases.json.tmp");
    if let Ok(text) = serde_json::to_string_pretty(table) {
        if fs::write(&staged, text).is_ok() {
            let _ = fs::rename(&staged, &path);
        }
    }
}

fn allocate_port_block_in(store_dir: &Path, worktree_path: &Path) -> WorktreePortLease {
    let _guard = PORT_LEASE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = normalize_lease_key(worktree_path);
    let mut table = read_lease_table(store_dir);
    if let Some(existing) = table.leases.get(&key).copied() {
        return existing;
    }
    let used_starts: BTreeSet<u16> = table.leases.values().map(|l| l.port_start).collect();
    let mut start = PORT_BLOCK_BASE;
    while start <= PORT_BLOCK_MAX && used_starts.contains(&start) {
        start = start.saturating_add(PORT_BLOCK_SIZE);
    }
    let lease = WorktreePortLease {
        port_start: start,
        port_end: start.saturating_add(PORT_BLOCK_SIZE - 1),
    };
    table.leases.insert(key, lease);
    write_lease_table(store_dir, &table);
    lease
}

fn peek_port_block_in(store_dir: &Path, worktree_path: &Path) -> Option<WorktreePortLease> {
    let _guard = PORT_LEASE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = normalize_lease_key(worktree_path);
    let table = read_lease_table(store_dir);
    table.leases.get(&key).copied()
}

fn release_port_block_in(store_dir: &Path, worktree_path: &Path) -> bool {
    let _guard = PORT_LEASE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = normalize_lease_key(worktree_path);
    let raw_key = crate::engine::process::plain_path_text(&worktree_path.to_string_lossy());
    let mut table = read_lease_table(store_dir);
    let removed = table.leases.remove(&key).is_some() || table.leases.remove(&raw_key).is_some();
    if removed {
        write_lease_table(store_dir, &table);
    }
    removed
}

/// Allocates (or returns the existing) 10-port lease block for `worktree_path`.
pub fn allocate_worktree_port_block(worktree_path: &Path) -> WorktreePortLease {
    match port_leases_store() {
        Ok(dir) => allocate_port_block_in(&dir, worktree_path),
        Err(_) => WorktreePortLease {
            port_start: PORT_BLOCK_BASE,
            port_end: PORT_BLOCK_BASE + PORT_BLOCK_SIZE - 1,
        },
    }
}

/// Returns the currently leased 10-port block for `worktree_path`, if any.
pub fn peek_worktree_port_block(worktree_path: &Path) -> Option<WorktreePortLease> {
    port_leases_store()
        .ok()
        .and_then(|dir| peek_port_block_in(&dir, worktree_path))
}

/// Releases the 10-port lease held by `worktree_path` when the worktree is removed.
pub fn release_worktree_port_block(worktree_path: &Path) {
    if let Ok(dir) = port_leases_store() {
        let _ = release_port_block_in(&dir, worktree_path);
    }
}

/// Builds the full `WAYLODE_*` and `GITPULSE_*` environment variable list for
/// any worktree lifecycle hook or Run action.
pub fn build_worktree_hook_env(
    repo_root: &Path,
    worktree_dir: &Path,
    branch: Option<&str>,
    target_branch: Option<&str>,
    lease: WorktreePortLease,
) -> Vec<(String, String)> {
    let root_path = crate::engine::process::plain_path_text(&repo_root.to_string_lossy());
    let wt_path = crate::engine::process::plain_path_text(&worktree_dir.to_string_lossy());
    let workspace_name = worktree_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("worktree")
        .to_string();
    let port_start = lease.port_start.to_string();
    let port_end = lease.port_end.to_string();
    let branch_text = branch.unwrap_or("").to_string();

    let mut vars = vec![
        ("WAYLODE_ROOT_PATH".to_string(), root_path.clone()),
        ("WAYLODE_WORKSPACE_NAME".to_string(), workspace_name.clone()),
        ("WAYLODE_PORT".to_string(), port_start.clone()),
        ("WAYLODE_PORT_END".to_string(), port_end.clone()),
        ("WAYLODE_WORKTREE_PATH".to_string(), wt_path.clone()),
        ("WAYLODE_BRANCH".to_string(), branch_text.clone()),
        ("GITPULSE_ROOT_PATH".to_string(), root_path),
        ("GITPULSE_WORKSPACE_NAME".to_string(), workspace_name),
        ("GITPULSE_PORT".to_string(), port_start),
        ("GITPULSE_PORT_END".to_string(), port_end),
        ("GITPULSE_WORKTREE_PATH".to_string(), wt_path),
        ("GITPULSE_BRANCH".to_string(), branch_text),
    ];
    if let Some(target) = target_branch {
        vars.push(("WAYLODE_TARGET_BRANCH".to_string(), target.to_string()));
        vars.push(("GITPULSE_TARGET_BRANCH".to_string(), target.to_string()));
    }
    vars
}

/// The command gate as hooks are handed it: the repository and the argv
/// (program first), like [`crate::engine::worktree`]'s teardown gate.
type HookGate<'a> = &'a dyn Fn(&str, &[&str]) -> Result<(), String>;

/// Runs this repository's `hook_name` commands in `worktree_dir` (approved shared
/// hooks first, then optional per-repo local overrides). The one entry point.
///
/// * No file and no local overrides, or nothing listed for the hook: nothing to do, no outcome.
/// * A file that does not parse: an error. Never a fallback.
/// * Shared file not approved (never, or the file changed since): shared commands do not run
///   and `skipped` says so.
/// * Every command (shared and local) is judged by the harness gate and recorded in the
///   ledger as `sh -c <command>` (or `cmd /C <command>`), then run under a deadline.
pub fn run_repo_hooks(
    repo_root: &Path,
    worktree_dir: &Path,
    hook_name: &str,
    extra_env: &[(&str, &str)],
) -> Result<HookOutcome, CommandError> {
    run_repo_hooks_dual_with(
        &approval_store()?,
        &local_overrides_store()?,
        repo_root,
        worktree_dir,
        hook_name,
        current_os_key(),
        extra_env,
        &|repo, argv| crate::harness::guard_command(repo, argv).map(|_| ()),
        HOOK_TIMEOUT,
    )
}

#[cfg(test)]
fn run_repo_hooks_with(
    store: &Path,
    repo_root: &Path,
    worktree_dir: &Path,
    hook_name: &str,
    extra_env: &[(&str, &str)],
    gate: HookGate<'_>,
    timeout: std::time::Duration,
) -> Result<HookOutcome, CommandError> {
    let empty_local = store.join("__no_local_overrides__");
    run_repo_hooks_dual_with(
        store,
        &empty_local,
        repo_root,
        worktree_dir,
        hook_name,
        current_os_key(),
        extra_env,
        gate,
        timeout,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_repo_hooks_dual_with(
    store: &Path,
    local_store: &Path,
    repo_root: &Path,
    worktree_dir: &Path,
    hook_name: &str,
    os_key: &str,
    extra_env: &[(&str, &str)],
    gate: HookGate<'_>,
    timeout: std::time::Duration,
) -> Result<HookOutcome, CommandError> {
    let loaded = read_hooks_file(repo_root)?;
    let local = read_local_hooks_in(local_store, repo_root)?;

    let mut commands_to_run: Vec<String> = Vec::new();
    let mut skipped: Option<String> = None;

    if let Some(ref shared) = loaded {
        let shared_cmds = shared.config.effective_commands(hook_name, os_key)?;
        if shared_cmds.iter().any(|c| !c.trim().is_empty()) {
            // Security Gate: Untrusted repositories must NEVER execute hooks.
            crate::repository_trust::require(repo_root)?;
            if !is_approved(store, repo_root, shared)? {
                skipped = Some(format!(
                    "{} lists {hook_name} commands that have not been approved, so none ran. \
                     Review and approve the file in Worktree Environment settings.",
                    shared.file
                ));
            } else {
                commands_to_run.extend(
                    shared_cmds
                        .iter()
                        .map(|c| c.trim().to_string())
                        .filter(|c| !c.is_empty()),
                );
            }
        }
    }

    if let Some(ref local_cfg) = local {
        let local_cmds = local_cfg.effective_commands(hook_name, os_key)?;
        if local_cmds.iter().any(|c| !c.trim().is_empty()) {
            // Security Gate: Untrusted repositories must NEVER execute local overrides either.
            crate::repository_trust::require(repo_root)?;
            commands_to_run.extend(
                local_cmds
                    .iter()
                    .map(|c| c.trim().to_string())
                    .filter(|c| !c.is_empty()),
            );
        }
    }

    if commands_to_run.is_empty() {
        return Ok(HookOutcome {
            results: Vec::new(),
            skipped,
        });
    }

    let repo_text = repo_root
        .to_str()
        .ok_or("Repository path is not UTF-8")?
        .to_string();
    let program: &[&str] = if cfg!(target_os = "windows") {
        &["cmd", "/C"]
    } else {
        &["sh", "-c"]
    };
    // Judge every command before any runs, so a refused third command does
    // not leave the first two already executed.
    for command in &commands_to_run {
        let argv = [program[0], program[1], command.as_str()];
        gate(&repo_text, &argv)
            .map_err(|e| format!("Hook '{hook_name}' command '{command}' was refused: {e}"))?;
    }
    let results = execute_worktree_hooks_within(
        repo_root,
        worktree_dir,
        &commands_to_run,
        hook_name,
        extra_env,
        timeout,
    )?;
    Ok(HookOutcome { results, skipped })
}

/// Executes a named custom Run action in `worktree_dir` with full security gating
/// (`repository_trust::require`, exact-file approval for shared actions,
/// `harness::guard_command`, `run_bounded_capped` timeout) and injected `WAYLODE_*`/`GITPULSE_*` env vars.
pub fn run_worktree_action(
    repo_root: &Path,
    worktree_dir: &Path,
    action_id: &str,
    branch: Option<&str>,
) -> Result<HookExecutionResult, CommandError> {
    let lease = allocate_worktree_port_block(worktree_dir);
    let owned_env = build_worktree_hook_env(repo_root, worktree_dir, branch, None, lease);
    let env_refs: Vec<(&str, &str)> = owned_env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    run_worktree_action_with(
        &approval_store()?,
        &local_overrides_store()?,
        repo_root,
        worktree_dir,
        action_id,
        current_os_key(),
        &env_refs,
        &|repo, argv| crate::harness::guard_command(repo, argv).map(|_| ()),
        HOOK_TIMEOUT,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_worktree_action_with(
    store: &Path,
    local_store: &Path,
    repo_root: &Path,
    worktree_dir: &Path,
    action_id: &str,
    os_key: &str,
    extra_env: &[(&str, &str)],
    gate: HookGate<'_>,
    timeout: std::time::Duration,
) -> Result<HookExecutionResult, CommandError> {
    crate::repository_trust::require(repo_root)?;
    let trimmed_id = action_id.trim();
    if trimmed_id.is_empty() {
        return Err("Run action id must not be empty".into());
    }

    // Check local overrides first (user-owned, no shared-file approval needed).
    let local = read_local_hooks_in(local_store, repo_root)?;
    let command = if let Some(action) = local
        .as_ref()
        .and_then(|cfg| cfg.run_actions.iter().find(|a| a.id == trimmed_id))
    {
        action.effective_command(os_key).trim().to_string()
    } else if let Some(shared) = read_hooks_file(repo_root)? {
        let Some(action) = shared
            .config
            .run_actions
            .iter()
            .find(|a| a.id == trimmed_id)
        else {
            return Err(format!("Worktree run action '{trimmed_id}' not found").into());
        };
        if !is_approved(store, repo_root, &shared)? {
            return Err(format!(
                "{} has not been approved. Review and approve it in Worktree Environment settings before running '{trimmed_id}'.",
                shared.file
            )
            .into());
        }
        action.effective_command(os_key).trim().to_string()
    } else {
        return Err(format!("Worktree run action '{trimmed_id}' not found").into());
    };

    if command.is_empty() {
        return Err(format!("Worktree run action '{trimmed_id}' has an empty command").into());
    }

    let repo_text = repo_root
        .to_str()
        .ok_or("Repository path is not UTF-8")?
        .to_string();
    let program: &[&str] = if cfg!(target_os = "windows") {
        &["cmd", "/C"]
    } else {
        &["sh", "-c"]
    };
    let argv = [program[0], program[1], command.as_str()];
    gate(&repo_text, &argv)
        .map_err(|e| format!("Run action '{trimmed_id}' command '{command}' was refused: {e}"))?;

    let hook_label = format!("run_action:{trimmed_id}");
    let mut results = execute_worktree_hooks_within(
        repo_root,
        worktree_dir,
        &[command],
        &hook_label,
        extra_env,
        timeout,
    )?;
    results
        .pop()
        .ok_or_else(|| format!("Run action '{trimmed_id}' produced no result").into())
}

// ---- Conductor import & heuristic script detection (read-only drafts) ------

fn json_string_or_list(value: &serde_json::Value) -> Vec<String> {
    match value {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Vec::new()
            } else {
                vec![trimmed.to_string()]
            }
        }
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::trim))
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// Read-only importer for `conductor.json` or `.conductor/settings.toml`.
/// Returns an editable draft; never writes files or grants approval.
pub fn import_conductor_hooks(repo_root: &Path) -> Result<WorktreeHooksImportDraft, CommandError> {
    let json_path = repo_root.join("conductor.json");
    if let Ok(meta) = fs::symlink_metadata(&json_path) {
        if meta.is_file() && meta.len() <= MAX_HOOKS_FILE_BYTES {
            let text = fs::read_to_string(&json_path)
                .map_err(|e| format!("Cannot read conductor.json: {e}"))?;
            let value: serde_json::Value =
                serde_json::from_str(&text).map_err(|e| format!("Invalid conductor.json: {e}"))?;
            let scripts = value.get("scripts").unwrap_or(&value);
            let mut config = WorktreeHooksConfig::default();
            let mut notes = Vec::new();
            if let Some(v) = scripts.get("setup").or_else(|| value.get("setupScript")) {
                config.post_create = json_string_or_list(v);
            }
            if let Some(v) = scripts
                .get("archive")
                .or_else(|| value.get("archiveScript"))
            {
                config.pre_remove = json_string_or_list(v);
            }
            if let Some(v) = scripts.get("run").or_else(|| value.get("runScript")) {
                for (idx, cmd) in json_string_or_list(v).into_iter().enumerate() {
                    let id = if idx == 0 {
                        "run".to_string()
                    } else {
                        format!("run_{}", idx + 1)
                    };
                    let label = if idx == 0 {
                        "Run".to_string()
                    } else {
                        format!("Run {}", idx + 1)
                    };
                    config.run_actions.push(WorktreeRunAction {
                        id,
                        label,
                        command: cmd,
                        os_overrides: BTreeMap::new(),
                    });
                }
            }
            notes.push(
                "Imported draft from conductor.json. Review, save, and approve before running."
                    .to_string(),
            );
            return Ok(WorktreeHooksImportDraft {
                source: "conductor.json".to_string(),
                config,
                notes,
            });
        }
    }

    let toml_path = repo_root.join(".conductor").join("settings.toml");
    if let Ok(meta) = fs::symlink_metadata(&toml_path) {
        if meta.is_file() && meta.len() <= MAX_HOOKS_FILE_BYTES {
            let text = fs::read_to_string(&toml_path)
                .map_err(|e| format!("Cannot read .conductor/settings.toml: {e}"))?;
            let mut config = WorktreeHooksConfig::default();
            let mut section = "";
            for (index, line) in text.lines().enumerate() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if trimmed.starts_with('[') && trimmed.ends_with(']') && !trimmed.contains('=') {
                    section = trimmed[1..trimmed.len() - 1].trim();
                    continue;
                }
                if !section.is_empty() && section != "scripts" {
                    continue;
                }
                let Some((key, val)) = trimmed.split_once('=') else {
                    continue;
                };
                let key = key.trim();
                if !matches!(key, "setup" | "archive" | "run") {
                    continue;
                }
                let items = parse_toml_strings(val.trim()).map_err(|e| {
                    e.wrap(|e| format!(".conductor/settings.toml line {}: {key}: {e}", index + 1))
                })?;
                match key {
                    "setup" => config.post_create = items,
                    "archive" => config.pre_remove = items,
                    "run" => {
                        for (idx, cmd) in items.into_iter().enumerate() {
                            config.run_actions.push(WorktreeRunAction {
                                id: if idx == 0 {
                                    "run".to_string()
                                } else {
                                    format!("run_{}", idx + 1)
                                },
                                label: if idx == 0 {
                                    "Run".to_string()
                                } else {
                                    format!("Run {}", idx + 1)
                                },
                                command: cmd,
                                os_overrides: BTreeMap::new(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            return Ok(WorktreeHooksImportDraft {
                source: ".conductor/settings.toml".to_string(),
                config,
                notes: vec![
                    "Imported draft from .conductor/settings.toml. Review, save, and approve before running."
                        .to_string(),
                ],
            });
        }
    }

    Err("No conductor.json or .conductor/settings.toml found in this repository".into())
}

/// Heuristic read-only detector inspecting `package.json`, `Cargo.toml`, and `Makefile`.
/// Returns an editable draft; never writes files or grants approval.
pub fn detect_worktree_scripts(repo_root: &Path) -> Result<WorktreeHooksImportDraft, CommandError> {
    let mut config = WorktreeHooksConfig::default();
    let mut sources: Vec<&str> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    // 1. package.json
    let pkg_path = repo_root.join("package.json");
    if let Ok(meta) = fs::symlink_metadata(&pkg_path) {
        if meta.is_file() && meta.len() <= MAX_WORKTREE_INCLUDE_BYTES {
            if let Ok(text) = fs::read_to_string(&pkg_path) {
                if let Ok(pkg) = serde_json::from_str::<serde_json::Value>(&text) {
                    sources.push("package.json");
                    let (install_cmd, runner) = if repo_root.join("bun.lock").exists()
                        || repo_root.join("bun.lockb").exists()
                    {
                        ("bun install --frozen-lockfile", "bun run")
                    } else if repo_root.join("pnpm-lock.yaml").exists() {
                        ("pnpm install --frozen-lockfile", "pnpm run")
                    } else if repo_root.join("yarn.lock").exists() {
                        ("yarn install --frozen-lockfile", "yarn")
                    } else {
                        ("npm ci", "npm run")
                    };
                    config.post_create.push(install_cmd.to_string());
                    if let Some(scripts) = pkg.get("scripts").and_then(|v| v.as_object()) {
                        if scripts.contains_key("test") {
                            config.pre_merge.push(format!("{runner} test"));
                        }
                        for (script_key, label) in [
                            ("dev", "Dev server"),
                            ("start", "Start"),
                            ("build", "Build"),
                            ("test", "Test"),
                        ] {
                            if scripts.contains_key(script_key) {
                                config.run_actions.push(WorktreeRunAction {
                                    id: script_key.to_string(),
                                    label: label.to_string(),
                                    command: format!("{runner} {script_key}"),
                                    os_overrides: BTreeMap::new(),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Cargo.toml
    let cargo_path = repo_root.join("Cargo.toml");
    if let Ok(meta) = fs::symlink_metadata(&cargo_path) {
        if meta.is_file() && meta.len() <= MAX_WORKTREE_INCLUDE_BYTES {
            sources.push("Cargo.toml");
            config.post_create.push("cargo fetch".to_string());
            config.pre_merge.push("cargo test".to_string());
            if !config.run_actions.iter().any(|a| a.id == "cargo_run") {
                config.run_actions.push(WorktreeRunAction {
                    id: "cargo_run".to_string(),
                    label: "Cargo run".to_string(),
                    command: "cargo run".to_string(),
                    os_overrides: BTreeMap::new(),
                });
            }
        }
    }

    // 3. Makefile
    let make_path = repo_root.join("Makefile");
    if let Ok(meta) = fs::symlink_metadata(&make_path) {
        if meta.is_file() && meta.len() <= MAX_WORKTREE_INCLUDE_BYTES {
            if let Ok(text) = fs::read_to_string(&make_path) {
                let mut targets = BTreeSet::new();
                for line in text.lines() {
                    if let Some((lhs, _)) = line.split_once(':') {
                        let target = lhs.trim();
                        if !target.is_empty()
                            && !target.starts_with('.')
                            && !target.contains(' ')
                            && !target.contains('$')
                        {
                            targets.insert(target.to_string());
                        }
                    }
                }
                if !targets.is_empty() {
                    sources.push("Makefile");
                    if targets.contains("setup") && config.post_create.is_empty() {
                        config.post_create.push("make setup".to_string());
                    } else if targets.contains("install") && config.post_create.is_empty() {
                        config.post_create.push("make install".to_string());
                    }
                    if targets.contains("test") && config.pre_merge.is_empty() {
                        config.pre_merge.push("make test".to_string());
                    }
                    if targets.contains("clean") && config.pre_remove.is_empty() {
                        config.pre_remove.push("make clean".to_string());
                    }
                    for (t, label) in [("dev", "Make dev"), ("run", "Make run")] {
                        if targets.contains(t) && !config.run_actions.iter().any(|a| a.id == t) {
                            config.run_actions.push(WorktreeRunAction {
                                id: format!("make_{t}"),
                                label: label.to_string(),
                                command: format!("make {t}"),
                                os_overrides: BTreeMap::new(),
                            });
                        }
                    }
                }
            }
        }
    }

    if sources.is_empty() {
        notes.push(
            "No package.json, Cargo.toml, or Makefile detected; start with custom commands."
                .to_string(),
        );
    } else {
        notes.push(format!(
            "Detected draft scripts from {}. Nothing has been saved or approved yet.",
            sources.join(", ")
        ));
    }

    Ok(WorktreeHooksImportDraft {
        source: if sources.is_empty() {
            "none".to_string()
        } else {
            sources.join(", ")
        },
        config,
        notes,
    })
}

// ---- .worktreeinclude editor -----------------------------------------------

/// Reads `<repo_root>/.worktreeinclude` and runs `scan_worktree_include`.
pub fn read_worktree_include(repo_root: &Path) -> Result<WorktreeIncludeDocument, CommandError> {
    let scan = scan_worktree_include(repo_root);
    let path = repo_root.join(WORKTREE_INCLUDE_FILE);
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(WorktreeIncludeDocument {
                present: false,
                content: String::new(),
                scan,
            });
        }
        Err(e) => return Err(format!("Cannot inspect {WORKTREE_INCLUDE_FILE}: {e}").into()),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!("{WORKTREE_INCLUDE_FILE} is a symlink or non-regular file").into());
    }
    if meta.len() > MAX_WORKTREE_INCLUDE_BYTES {
        return Err(format!(
            "{WORKTREE_INCLUDE_FILE} exceeds the {MAX_WORKTREE_INCLUDE_BYTES} byte limit"
        )
        .into());
    }
    let content = fs::read_to_string(&path)
        .map_err(|e| format!("Cannot read {WORKTREE_INCLUDE_FILE}: {e}"))?;
    Ok(WorktreeIncludeDocument {
        present: true,
        content,
        scan,
    })
}

/// Saves `<repo_root>/.worktreeinclude` atomically (refusing symlinks) and returns
/// the updated secret-copy scan report.
pub fn save_worktree_include(
    repo_root: &Path,
    content: &str,
) -> Result<WorktreeIncludeDocument, CommandError> {
    crate::repository_trust::require(repo_root)?;
    if (content.len() as u64) > MAX_WORKTREE_INCLUDE_BYTES {
        return Err(format!(
            "{WORKTREE_INCLUDE_FILE} exceeds the {MAX_WORKTREE_INCLUDE_BYTES} byte limit"
        )
        .into());
    }
    let path = repo_root.join(WORKTREE_INCLUDE_FILE);
    if let Ok(meta) = fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!(
                "Refusing to overwrite {WORKTREE_INCLUDE_FILE}: not a regular file"
            )
            .into());
        }
    }
    let staged = repo_root.join(".worktreeinclude.tmp");
    fs::write(&staged, content)
        .map_err(|e| format!("Cannot write {WORKTREE_INCLUDE_FILE}: {e}"))?;
    fs::rename(&staged, &path).map_err(|e| format!("Cannot save {WORKTREE_INCLUDE_FILE}: {e}"))?;
    let scan = scan_worktree_include(repo_root);
    Ok(WorktreeIncludeDocument {
        present: true,
        content: content.to_string(),
        scan,
    })
}

/// Wall clock allowed one hook command. Generous — a post_create hook may
/// install dependencies — but finite.
const HOOK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Bytes of stdout kept per hook command; the rest is drained and dropped.
const HOOK_OUTPUT_CAP: usize = 1024 * 1024;

fn execute_worktree_hooks_within(
    repo_root: &Path,
    worktree_dir: &Path,
    commands: &[String],
    hook_name: &str,
    extra_env: &[(&str, &str)],
    timeout: std::time::Duration,
) -> Result<Vec<HookExecutionResult>, CommandError> {
    if commands.is_empty() {
        return Ok(Vec::new());
    }

    // Security Gate: Untrusted repositories must NEVER execute hooks.
    crate::repository_trust::require(repo_root)?;

    let mut results = Vec::new();

    for cmd_str in commands {
        let trimmed = cmd_str.trim();
        if trimmed.is_empty() {
            continue;
        }

        let start = std::time::Instant::now();

        #[cfg(target_os = "windows")]
        let mut child = Command::new("cmd");
        #[cfg(target_os = "windows")]
        child.args(["/C", trimmed]);

        #[cfg(not(target_os = "windows"))]
        let mut child = Command::new("sh");
        #[cfg(not(target_os = "windows"))]
        child.args(["-c", trimmed]);

        child.current_dir(worktree_dir);

        for (k, v) in extra_env {
            child.env(k, v);
        }

        // Through the bounded runner, like every other spawn outside the git
        // seam: a hook that hangs (a dev server started by mistake, a prompt
        // waiting on a terminal that is not there) is killed with its process
        // tree at the deadline instead of hanging worktree creation, and its
        // output is capped. It was `child.output()`: no deadline, no cap.
        let output = match crate::engine::process::run_bounded_capped(
            child,
            "worktree hook",
            timeout,
            None,
            HOOK_OUTPUT_CAP,
        ) {
            Ok(out) => out,
            Err(e) => {
                return Err(e.wrap(|e| {
                    format!("Hook '{hook_name}' command '{trimmed}' did not complete: {e}")
                }));
            }
        };

        let duration_ms = start.elapsed().as_millis() as u64;
        let success = output.success;
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();

        let res = HookExecutionResult {
            hook_name: hook_name.to_string(),
            command: trimmed.to_string(),
            success,
            exit_code: Some(output.status_code),
            stdout,
            stderr,
            duration_ms,
        };

        let failed = !success;
        results.push(res);

        if failed {
            return Err(format!(
                "Hook '{hook_name}' command '{trimmed}' failed with exit code {:?}: {}",
                Some(output.status_code),
                results.last().map(|r| &r.stderr).unwrap_or(&String::new())
            )
            .into());
        }
    }

    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// A hook that never finishes is killed at the deadline and reported,
    /// instead of hanging worktree creation: it ran through `output()` with
    /// no deadline at all.
    #[cfg(unix)]
    #[test]
    fn a_hanging_hook_is_killed_at_the_deadline() {
        let repo = crate::test_support::git_repo();
        let started = std::time::Instant::now();
        let result = execute_worktree_hooks_within(
            repo.path(),
            repo.path(),
            &["sleep 30".to_string()],
            "post_create",
            &[],
            std::time::Duration::from_secs(1),
        );
        let elapsed = started.elapsed();
        let err = result.expect_err("a hook past its deadline must fail");
        assert!(
            err.contains("did not complete"),
            "{err}",
            err = err.message()
        );
        assert!(
            elapsed < crate::test_support::coverage_relaxed(std::time::Duration::from_secs(10)),
            "the hook ran {elapsed:?} against a 1s deadline"
        );
    }

    /// A finishing hook still reports its output and status.
    #[cfg(unix)]
    #[test]
    fn a_finishing_hook_reports_output_and_status() {
        let repo = crate::test_support::git_repo();
        let results = execute_worktree_hooks_within(
            repo.path(),
            repo.path(),
            &["echo hello".to_string()],
            "post_create",
            &[("GP_HOOK_TEST", "1")],
            HOOK_TIMEOUT,
        )
        .expect("hook runs");
        assert_eq!(results.len(), 1);
        assert!(results[0].success);
        assert_eq!(results[0].exit_code, Some(0));
        assert_eq!(results[0].stdout.trim(), "hello");
        let failed = execute_worktree_hooks_within(
            repo.path(),
            repo.path(),
            &["exit 3".to_string()],
            "pre_merge",
            &[],
            HOOK_TIMEOUT,
        )
        .expect_err("a failing hook fails");
        assert!(
            failed.contains("Some(3)"),
            "{failed}",
            failed = failed.message()
        );
    }

    fn allow(_: &str, _: &[&str]) -> Result<(), String> {
        Ok(())
    }

    fn write_hooks(repo: &Path, name: &str, content: &str) {
        fs::create_dir_all(repo.join(".gitpulse")).unwrap();
        fs::write(repo.join(".gitpulse").join(name), content).unwrap();
    }

    fn run(store: &Path, repo: &Path, gate: HookGate<'_>) -> Result<HookOutcome, CommandError> {
        run_repo_hooks_with(
            store,
            repo,
            repo,
            "post_create",
            &[],
            gate,
            std::time::Duration::from_secs(30),
        )
    }

    const TOUCH: &str = r#"{"worktree":{"post_create":["touch ran.marker"]}}"#;

    /// Repository content alone must not run commands: a hooks file nobody
    /// approved is reported and nothing executes. It ran everything it found.
    #[cfg(unix)]
    #[test]
    fn an_unapproved_hooks_file_runs_nothing() {
        let repo = crate::test_support::git_repo();
        let store = tempdir().unwrap();
        write_hooks(repo.path(), "hooks.json", TOUCH);
        let outcome = run(store.path(), repo.path(), &allow).unwrap();
        assert!(outcome.results.is_empty());
        let why = outcome.skipped.expect("the skip is reported");
        assert!(why.contains("not been approved"), "{why}");
        assert!(!repo.path().join("ran.marker").exists());
        let empty_local = store.path().join("__no_local__");
        let preview = preview_in(store.path(), &empty_local, repo.path())
            .unwrap()
            .unwrap();
        assert!(!preview.approved);
        assert_eq!(preview.config.post_create, vec!["touch ran.marker"]);
    }

    /// Approval is for the exact file: once approved the hooks run, and any
    /// edit — one added command, a whitespace change — asks again.
    #[cfg(unix)]
    #[test]
    fn an_approval_covers_only_the_exact_file_and_a_change_asks_again() {
        let repo = crate::test_support::git_repo();
        let store = tempdir().unwrap();
        write_hooks(repo.path(), "hooks.json", TOUCH);
        approve_in(store.path(), repo.path(), TOUCH).unwrap();
        let outcome = run(store.path(), repo.path(), &allow).unwrap();
        assert_eq!(outcome.results.len(), 1);
        assert!(outcome.skipped.is_none());
        assert!(repo.path().join("ran.marker").exists());
        fs::remove_file(repo.path().join("ran.marker")).unwrap();

        let edited = format!("{TOUCH} ");
        write_hooks(repo.path(), "hooks.json", &edited);
        let outcome = run(store.path(), repo.path(), &allow).unwrap();
        assert!(outcome.skipped.is_some(), "a changed file must ask again");
        assert!(!repo.path().join("ran.marker").exists());
    }

    /// Approving records what the person saw, not what is on disk a moment
    /// later.
    #[test]
    fn approval_of_stale_content_is_refused() {
        let repo = crate::test_support::git_repo();
        let store = tempdir().unwrap();
        write_hooks(repo.path(), "hooks.json", TOUCH);
        let err = approve_in(store.path(), repo.path(), r#"{"worktree":{}}"#).unwrap_err();
        assert!(
            err.contains("changed after it was shown"),
            "{err}",
            err = err.message()
        );
        assert!(!is_approved_for_test(store.path(), repo.path()));
    }

    fn is_approved_for_test(store: &Path, repo: &Path) -> bool {
        let empty_local = store.join("__no_local__");
        preview_in(store, &empty_local, repo)
            .unwrap()
            .unwrap()
            .approved
    }

    /// An approval is per repository: the same text in another repository is
    /// not approved there.
    #[test]
    fn an_approval_does_not_cross_repositories() {
        let one = crate::test_support::git_repo();
        let two = crate::test_support::git_repo();
        let store = tempdir().unwrap();
        write_hooks(one.path(), "hooks.json", TOUCH);
        write_hooks(two.path(), "hooks.json", TOUCH);
        approve_in(store.path(), one.path(), TOUCH).unwrap();
        assert!(is_approved_for_test(store.path(), one.path()));
        assert!(!is_approved_for_test(store.path(), two.path()));
    }

    /// Every command goes through the gate before any runs, and a refusal
    /// stops the whole list: nothing ran, not even the commands before it.
    #[cfg(unix)]
    #[test]
    fn a_refused_command_stops_the_list_before_anything_runs() {
        let repo = crate::test_support::git_repo();
        let store = tempdir().unwrap();
        let content = r#"{"worktree":{"post_create":["touch first.marker","rm -rf everything"]}}"#;
        write_hooks(repo.path(), "hooks.json", content);
        approve_in(store.path(), repo.path(), content).unwrap();
        let judged = std::sync::Mutex::new(Vec::new());
        let gate = |_: &str, argv: &[&str]| -> Result<(), String> {
            judged.lock().unwrap().push(argv.join(" "));
            if argv[2].starts_with("rm") {
                Err("refused by policy".to_string())
            } else {
                Ok(())
            }
        };
        let err = run(store.path(), repo.path(), &gate).unwrap_err();
        assert!(
            err.contains("rm -rf everything") && err.contains("refused"),
            "{err}",
            err = err.message()
        );
        assert!(!repo.path().join("first.marker").exists());
        assert_eq!(
            *judged.lock().unwrap(),
            vec!["sh -c touch first.marker", "sh -c rm -rf everything"]
        );
    }

    /// A hooks.json that does not parse is an error. It used to fall back to
    /// hooks.toml, or to no hooks at all.
    #[test]
    fn a_hooks_json_that_does_not_parse_is_an_error_not_a_fallback() {
        let repo = crate::test_support::git_repo();
        let store = tempdir().unwrap();
        write_hooks(repo.path(), "hooks.json", "{ not json");
        write_hooks(
            repo.path(),
            "hooks.toml",
            "[worktree]\npost_create = [\"echo hi\"]\n",
        );
        let err = run(store.path(), repo.path(), &allow).unwrap_err();
        assert!(
            err.contains("Invalid .gitpulse/hooks.json"),
            "{err}",
            err = err.message()
        );
        let empty_local = store.path().join("__no_local__");
        let err = preview_in(store.path(), &empty_local, repo.path()).unwrap_err();
        assert!(
            err.contains("Invalid .gitpulse/hooks.json"),
            "{err}",
            err = err.message()
        );
    }

    /// A file over the bound is refused rather than read into an approval.
    #[test]
    fn an_oversized_hooks_file_is_refused() {
        let repo = crate::test_support::git_repo();
        let big = format!(
            "{{\"worktree\":{{\"post_create\":[\"{}\"]}}}}",
            "x".repeat(MAX_HOOKS_FILE_BYTES as usize)
        );
        write_hooks(repo.path(), "hooks.json", &big);
        let err = read_hooks_file(repo.path()).unwrap_err();
        assert!(err.contains("over the"), "{err}", err = err.message());
    }

    /// The TOML reader split on every comma, cutting `a, b` inside one command
    /// in two; strings now own their commas, and what it cannot read is an
    /// error.
    #[test]
    fn toml_commands_keep_their_commas_and_malformed_values_are_errors() {
        let parsed = parse_simple_toml_hooks(
            "[worktree]\npost_create = [\"echo a, b\", 'x \"y\"'] # note\npre_merge = \"make test\"\n",
        )
        .unwrap();
        assert_eq!(parsed.post_create, vec!["echo a, b", "x \"y\""]);
        assert_eq!(parsed.pre_merge, vec!["make test"]);
        for bad in [
            "[worktree]\npost_create = [\"a\",\n",
            "[worktree]\npost_create = npm ci\n",
            "[worktree]\npost_create = [\"a\" \"b\"]\n",
            "[worktree]\npost_create = [\"a\"] trailing\n",
        ] {
            assert!(parse_simple_toml_hooks(bad).is_err(), "{bad}");
        }
    }

    /// The lists at the top level, without the `worktree` envelope, are read:
    /// they parsed as an empty envelope and were silently dropped.
    #[test]
    fn flat_json_lists_are_read() {
        let parsed = parse_json_hooks(r#"{"post_merge":["echo done"]}"#).unwrap();
        assert_eq!(parsed.post_merge, vec!["echo done"]);
        assert!(parse_json_hooks("[1]").is_err());
    }

    #[test]
    fn test_load_hooks_from_toml() {
        let temp = tempdir().unwrap();
        let dot_gitpulse = temp.path().join(".gitpulse");
        fs::create_dir_all(&dot_gitpulse).unwrap();

        let toml_content = r#"
[worktree]
post_create = ["echo post_create_done"]
pre_merge = ["echo pre_merge_done"]
post_merge = []
"#;
        fs::write(dot_gitpulse.join("hooks.toml"), toml_content).unwrap();

        let loaded = read_hooks_file(temp.path()).unwrap().unwrap().config;
        assert_eq!(loaded.post_create, vec!["echo post_create_done"]);
        assert_eq!(loaded.pre_merge, vec!["echo pre_merge_done"]);
        assert!(loaded.post_merge.is_empty());
    }

    #[test]
    fn os_overrides_select_active_os_and_fallback_to_default() {
        let mut os_overrides = BTreeMap::new();
        os_overrides.insert(
            "macos".to_string(),
            HookPhaseOverrides {
                post_create: Some(vec!["brew bundle".to_string()]),
                pre_remove: Some(vec!["rm -rf .mac-cache".to_string()]),
                ..HookPhaseOverrides::default()
            },
        );
        let cfg = WorktreeHooksConfig {
            post_create: vec!["npm ci".to_string()],
            pre_merge: vec!["npm test".to_string()],
            post_merge: vec![],
            pre_remove: vec!["rm -rf .cache".to_string()],
            run_actions: vec![WorktreeRunAction {
                id: "dev".to_string(),
                label: "Dev".to_string(),
                command: "npm run dev".to_string(),
                os_overrides: BTreeMap::from([(
                    "linux".to_string(),
                    "PORT=$WAYLODE_PORT npm run dev:linux".to_string(),
                )]),
            }],
            os_overrides,
        };

        assert_eq!(
            cfg.effective_commands("post_create", "macos").unwrap(),
            &["brew bundle"]
        );
        assert_eq!(
            cfg.effective_commands("pre_remove", "macos").unwrap(),
            &["rm -rf .mac-cache"]
        );
        // macos did not override pre_merge -> falls back to default
        assert_eq!(
            cfg.effective_commands("pre_merge", "macos").unwrap(),
            &["npm test"]
        );
        // linux has no phase override -> falls back to default
        assert_eq!(
            cfg.effective_commands("post_create", "linux").unwrap(),
            &["npm ci"]
        );
        // run action OS override
        assert_eq!(
            cfg.run_actions[0].effective_command("linux"),
            "PORT=$WAYLODE_PORT npm run dev:linux"
        );
        assert_eq!(cfg.run_actions[0].effective_command("macos"), "npm run dev");
    }

    #[cfg(unix)]
    #[test]
    fn dual_layer_runs_approved_shared_then_local_overrides_through_gate() {
        let repo = crate::test_support::git_repo();
        let store = tempdir().unwrap();
        let local_store = tempdir().unwrap();

        let shared_json = r#"{"worktree":{"post_create":["echo shared >> order.log"]}}"#;
        write_hooks(repo.path(), "hooks.json", shared_json);
        approve_in(store.path(), repo.path(), shared_json).unwrap();

        let local_cfg = WorktreeHooksConfig {
            post_create: vec!["echo local >> order.log".to_string()],
            ..WorktreeHooksConfig::default()
        };
        save_local_worktree_hooks_in(local_store.path(), repo.path(), local_cfg).unwrap();

        let judged = std::sync::Mutex::new(Vec::new());
        let gate = |_: &str, argv: &[&str]| -> Result<(), String> {
            judged.lock().unwrap().push(argv[2].to_string());
            Ok(())
        };

        let outcome = run_repo_hooks_dual_with(
            store.path(),
            local_store.path(),
            repo.path(),
            repo.path(),
            "post_create",
            "linux",
            &[],
            &gate,
            std::time::Duration::from_secs(30),
        )
        .unwrap();
        assert!(outcome.skipped.is_none());
        assert_eq!(outcome.results.len(), 2);
        assert_eq!(
            fs::read_to_string(repo.path().join("order.log")).unwrap(),
            "shared\nlocal\n"
        );
        assert_eq!(
            *judged.lock().unwrap(),
            vec!["echo shared >> order.log", "echo local >> order.log"]
        );
    }

    #[test]
    fn port_lease_allocator_isolates_parallel_worktrees_and_releases_on_removal() {
        let leases_dir = tempdir().unwrap();
        let wt_a = tempdir().unwrap();
        let wt_b = tempdir().unwrap();
        let wt_c = tempdir().unwrap();

        let lease_a = allocate_port_block_in(leases_dir.path(), wt_a.path());
        let lease_b = allocate_port_block_in(leases_dir.path(), wt_b.path());
        assert_eq!(lease_a.port_end - lease_a.port_start, PORT_BLOCK_SIZE - 1);
        assert_eq!(lease_b.port_end - lease_b.port_start, PORT_BLOCK_SIZE - 1);
        assert_ne!(lease_a.port_start, lease_b.port_start);
        assert!(lease_a.port_end < lease_b.port_start || lease_b.port_end < lease_a.port_start);

        // Idempotent for the same worktree
        assert_eq!(
            allocate_port_block_in(leases_dir.path(), wt_a.path()),
            lease_a
        );

        // Release wt_a and verify wt_c can reclaim the freed block
        assert!(release_port_block_in(leases_dir.path(), wt_a.path()));
        assert_eq!(peek_port_block_in(leases_dir.path(), wt_a.path()), None);
        let lease_c = allocate_port_block_in(leases_dir.path(), wt_c.path());
        assert_eq!(lease_c, lease_a);
    }

    #[test]
    fn build_worktree_hook_env_includes_waylode_and_gitpulse_vars() {
        let lease = WorktreePortLease {
            port_start: 40_010,
            port_end: 40_019,
        };
        let env = build_worktree_hook_env(
            Path::new("/repo/main"),
            Path::new("/repo/wt-feature"),
            Some("feat/auth"),
            Some("main"),
            lease,
        );
        let map: BTreeMap<String, String> = env.into_iter().collect();
        assert_eq!(
            map.get("WAYLODE_ROOT_PATH").map(String::as_str),
            Some("/repo/main")
        );
        assert_eq!(
            map.get("GITPULSE_ROOT_PATH").map(String::as_str),
            Some("/repo/main")
        );
        assert_eq!(
            map.get("WAYLODE_WORKSPACE_NAME").map(String::as_str),
            Some("wt-feature")
        );
        assert_eq!(
            map.get("GITPULSE_WORKSPACE_NAME").map(String::as_str),
            Some("wt-feature")
        );
        assert_eq!(map.get("WAYLODE_PORT").map(String::as_str), Some("40010"));
        assert_eq!(map.get("GITPULSE_PORT").map(String::as_str), Some("40010"));
        assert_eq!(
            map.get("WAYLODE_PORT_END").map(String::as_str),
            Some("40019")
        );
        assert_eq!(
            map.get("GITPULSE_PORT_END").map(String::as_str),
            Some("40019")
        );
        assert_eq!(
            map.get("WAYLODE_TARGET_BRANCH").map(String::as_str),
            Some("main")
        );
    }

    #[test]
    fn import_conductor_and_detect_scripts_are_read_only_drafts() {
        let repo = crate::test_support::git_repo();
        fs::write(
            repo.path().join("conductor.json"),
            r#"{"scripts":{"setup":"bun install","archive":"rm -rf .tmp","run":"bun dev"}}"#,
        )
        .unwrap();
        let imported = import_conductor_hooks(repo.path()).unwrap();
        assert_eq!(imported.source, "conductor.json");
        assert_eq!(imported.config.post_create, vec!["bun install"]);
        assert_eq!(imported.config.pre_remove, vec!["rm -rf .tmp"]);
        assert_eq!(imported.config.run_actions.len(), 1);
        assert_eq!(imported.config.run_actions[0].command, "bun dev");
        // Never writes .gitpulse/hooks.json automatically
        assert!(!repo.path().join(".gitpulse").join("hooks.json").exists());

        fs::write(
            repo.path().join("package.json"),
            r#"{"scripts":{"dev":"vite","test":"vitest run"}}"#,
        )
        .unwrap();
        let detected = detect_worktree_scripts(repo.path()).unwrap();
        assert!(detected.source.contains("package.json"));
        assert_eq!(detected.config.post_create, vec!["npm ci"]);
        assert_eq!(detected.config.pre_merge, vec!["npm run test"]);
        assert!(detected.config.run_actions.iter().any(|a| a.id == "dev"));
        assert!(!repo.path().join(".gitpulse").join("hooks.json").exists());
    }

    #[test]
    fn worktree_include_read_and_save_surface_secret_warnings() {
        let repo = crate::test_support::git_repo();
        let initial = read_worktree_include(repo.path()).unwrap();
        assert!(!initial.present);
        assert!(!initial.scan.has_warnings());

        let saved = save_worktree_include(repo.path(), ".env.example\n.env.local\n").unwrap();
        assert!(saved.present);
        assert!(saved.scan.has_warnings());
        assert_eq!(saved.scan.warnings.len(), 1);
        assert_eq!(saved.scan.warnings[0].pattern, ".env.local");
    }
}
