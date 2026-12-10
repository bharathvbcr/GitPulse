//! Declarative lifecycle hooks for Waylode worktrees.
//!
//! Allows teams and workflows to configure lifecycle steps in `.waylode/hooks.json`,
//! `.waylode/hooks.toml`, `.gitpulse/hooks.json`, `.gitpulse/hooks.toml`,
//! `conductor.json`, `.conductor/settings.toml`, or `.cursor/worktrees.json`:
//! - `post_create`: Run setup commands (e.g. `npm ci`, database seeding) in newly created worktrees.
//! - `pre_merge`: Run checks/tests prior to merging a worktree into main.
//! - `post_merge`: Run post-merge actions in the main checkout.
//! - `pre_remove`: Run teardown/archive commands before a worktree is deleted.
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
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Largest hooks file read. The whole file is shown to the approver and kept
/// as the approval, so it is bounded.
const MAX_HOOKS_FILE_BYTES: u64 = 64 * 1024;

/// Most commands one hook may list, and the longest one. A bound on what an
/// approver is asked to read in one sitting, not on legitimate setup scripts.
const MAX_HOOK_COMMANDS: usize = 32;
const MAX_HOOK_COMMAND_CHARS: usize = 4096;

/// Where approvals live, under the GitPulse configuration directory.
const APPROVAL_DIR: &str = "worktree-hook-approvals-v1";

/// Configuration read from a worktree hooks file (`.waylode/hooks.*`,
/// `.gitpulse/hooks.*`, `conductor.json`, `.conductor/settings.toml`, or
/// `.cursor/worktrees.json`).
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
}

impl WorktreeHooksConfig {
    fn commands(&self, hook_name: &str) -> Result<&[String], CommandError> {
        match hook_name {
            "post_create" => Ok(&self.post_create),
            "pre_merge" => Ok(&self.pre_merge),
            "post_merge" => Ok(&self.post_merge),
            "pre_remove" => Ok(&self.pre_remove),
            other => Err(format!("Unknown worktree hook '{other}'").into()),
        }
    }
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
/// whether it already is.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeHooksPreview {
    pub file: String,
    pub content: String,
    pub config: WorktreeHooksConfig,
    pub approved: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HooksFileFormat {
    WaylodeJson,
    WaylodeToml,
    ConductorJson,
    ConductorToml,
    CursorJson,
}

/// Supported hook config files in fixed precedence order.
const HOOKS_FILE_CANDIDATES: &[(&str, HooksFileFormat)] = &[
    (".waylode/hooks.json", HooksFileFormat::WaylodeJson),
    (".waylode/hooks.toml", HooksFileFormat::WaylodeToml),
    (".gitpulse/hooks.json", HooksFileFormat::WaylodeJson),
    (".gitpulse/hooks.toml", HooksFileFormat::WaylodeToml),
    ("conductor.json", HooksFileFormat::ConductorJson),
    (".conductor/settings.toml", HooksFileFormat::ConductorToml),
    (".cursor/worktrees.json", HooksFileFormat::CursorJson),
];

fn validate_config_limits(file: &str, config: &WorktreeHooksConfig) -> Result<(), CommandError> {
    for list in [
        &config.post_create,
        &config.pre_merge,
        &config.post_merge,
        &config.pre_remove,
    ] {
        if list.len() > MAX_HOOK_COMMANDS
            || list
                .iter()
                .any(|c| c.chars().count() > MAX_HOOK_COMMAND_CHARS)
        {
            return Err(format!(
                "Invalid {file}: a hook lists more than {MAX_HOOK_COMMANDS} commands or a command over {MAX_HOOK_COMMAND_CHARS} characters"
            )
            .into());
        }
    }
    Ok(())
}

/// Reads the highest-precedence worktree hooks file from `repo_root`.
///
/// Precedence order:
/// 1. `.waylode/hooks.json`
/// 2. `.waylode/hooks.toml`
/// 3. `.gitpulse/hooks.json`
/// 4. `.gitpulse/hooks.toml`
/// 5. `conductor.json`
/// 6. `.conductor/settings.toml`
/// 7. `.cursor/worktrees.json`
///
/// `Ok(None)` is "no hooks file". A file that cannot be read, is too large or
/// does not parse is an error: never fall back silently to a lower-precedence
/// file when a higher-precedence hooks file has an error.
fn read_hooks_file(repo_root: &Path) -> Result<Option<LoadedHooks>, CommandError> {
    for &(rel_path, format) in HOOKS_FILE_CANDIDATES {
        let path = repo_root.join(rel_path);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("Cannot read {rel_path}: {e}").into()),
        };
        if !meta.is_file() {
            return Err(format!("Refusing {rel_path}: it is not a regular file").into());
        }
        if meta.len() > MAX_HOOKS_FILE_BYTES {
            return Err(format!(
                "Refusing {rel_path}: {} bytes is over the {MAX_HOOKS_FILE_BYTES} byte limit",
                meta.len()
            )
            .into());
        }
        let content =
            fs::read_to_string(&path).map_err(|e| format!("Cannot read {rel_path}: {e}"))?;
        let config = match format {
            HooksFileFormat::WaylodeJson => parse_json_hooks(&content),
            HooksFileFormat::WaylodeToml => parse_simple_toml_hooks(&content),
            HooksFileFormat::ConductorJson => parse_conductor_json_hooks(&content),
            HooksFileFormat::ConductorToml => parse_conductor_toml_hooks(&content),
            HooksFileFormat::CursorJson => parse_cursor_worktrees_hooks(&content),
        }
        .map_err(|e| e.wrap(|e| format!("Invalid {rel_path}: {e}")))?;
        validate_config_limits(rel_path, &config)?;
        return Ok(Some(LoadedHooks {
            file: rel_path,
            content,
            config,
        }));
    }
    Ok(None)
}

/// Parses a JSON value that may be a single command string, an array of
/// command strings, or `null`.
fn parse_json_string_or_list(
    value: &serde_json::Value,
    field: &str,
) -> Result<Vec<String>, CommandError> {
    match value {
        serde_json::Value::Null => Ok(Vec::new()),
        serde_json::Value::String(s) => {
            if s.trim().is_empty() {
                Ok(Vec::new())
            } else {
                Ok(vec![s.clone()])
            }
        }
        serde_json::Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let s = item
                    .as_str()
                    .ok_or_else(|| format!("{field}: expected a string or array of strings"))?;
                if !s.trim().is_empty() {
                    out.push(s.to_string());
                }
            }
            Ok(out)
        }
        _ => Err(format!("{field}: expected a string or array of strings").into()),
    }
}

/// Parses Conductor `conductor.json`: maps `scripts.setup` -> `post_create`
/// and `scripts.archive` -> `pre_remove` (also accepts top-level `setup` and
/// `archive` when `scripts` is absent).
fn parse_conductor_json_hooks(content: &str) -> Result<WorktreeHooksConfig, CommandError> {
    let value: serde_json::Value = serde_json::from_str(content).map_err(|e| e.to_string())?;
    let object = value.as_object().ok_or("expected a JSON object")?;
    let scripts_obj = match object.get("scripts") {
        Some(scripts) => scripts
            .as_object()
            .ok_or("scripts: expected a JSON object")?,
        None => object,
    };
    let mut cfg = WorktreeHooksConfig::default();
    if let Some(setup) = scripts_obj.get("setup") {
        cfg.post_create = parse_json_string_or_list(setup, "setup")?;
    }
    if let Some(archive) = scripts_obj.get("archive") {
        cfg.pre_remove = parse_json_string_or_list(archive, "archive")?;
    }
    Ok(cfg)
}

/// Parses Conductor `.conductor/settings.toml`: maps `[scripts]` (or top-level)
/// `setup` -> `post_create` and `archive` -> `pre_remove`.
fn parse_conductor_toml_hooks(content: &str) -> Result<WorktreeHooksConfig, CommandError> {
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
        if current_section != "scripts" && !current_section.is_empty() {
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            return Err(format!("line {}: expected key = value", index + 1).into());
        };
        let key = key.trim();
        if !matches!(key, "setup" | "archive") {
            continue;
        }
        let items = parse_toml_strings(val.trim())
            .map_err(|e| e.wrap(|e| format!("line {}: {key}: {e}", index + 1)))?;
        match key {
            "setup" => cfg.post_create = items,
            _ => cfg.pre_remove = items,
        }
    }

    Ok(cfg)
}

/// Parses Cursor `.cursor/worktrees.json`, honoring OS-specific overrides
/// (`setup-worktree-unix` / `setup-worktree-windows`) over `setup-worktree`.
fn parse_cursor_worktrees_hooks(content: &str) -> Result<WorktreeHooksConfig, CommandError> {
    parse_cursor_worktrees_for_os(content, cfg!(target_os = "windows"))
}

fn parse_cursor_worktrees_for_os(
    content: &str,
    is_windows: bool,
) -> Result<WorktreeHooksConfig, CommandError> {
    let value: serde_json::Value = serde_json::from_str(content).map_err(|e| e.to_string())?;
    let object = value.as_object().ok_or("expected a JSON object")?;
    let generic = object
        .get("setup-worktree")
        .map(|v| parse_json_string_or_list(v, "setup-worktree"))
        .transpose()?;
    let unix = object
        .get("setup-worktree-unix")
        .map(|v| parse_json_string_or_list(v, "setup-worktree-unix"))
        .transpose()?;
    let windows = object
        .get("setup-worktree-windows")
        .map(|v| parse_json_string_or_list(v, "setup-worktree-windows"))
        .transpose()?;

    let selected = if is_windows { windows } else { unix }
        .or(generic)
        .unwrap_or_default();

    Ok(WorktreeHooksConfig {
        post_create: selected,
        ..WorktreeHooksConfig::default()
    })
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

/// Shows the hooks file for the approval dialog. `None`: there is none.
pub fn preview_worktree_hooks(
    repo_root: &Path,
) -> Result<Option<WorktreeHooksPreview>, CommandError> {
    preview_in(&approval_store()?, repo_root)
}

fn preview_in(
    store: &Path,
    repo_root: &Path,
) -> Result<Option<WorktreeHooksPreview>, CommandError> {
    let Some(loaded) = read_hooks_file(repo_root)? else {
        return Ok(None);
    };
    let approved = is_approved(store, repo_root, &loaded)?;
    Ok(Some(WorktreeHooksPreview {
        file: loaded.file.to_string(),
        content: loaded.content,
        config: loaded.config,
        approved,
    }))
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
        .ok_or("This repository has no worktree hooks file to approve")?;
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

#[derive(Serialize)]
struct WaylodeHooksEnvelope<'a> {
    worktree: &'a WorktreeHooksConfig,
}

fn normalize_config(config: &WorktreeHooksConfig) -> WorktreeHooksConfig {
    let clean = |list: &[String]| -> Vec<String> {
        list.iter()
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
            .collect()
    };
    WorktreeHooksConfig {
        post_create: clean(&config.post_create),
        pre_merge: clean(&config.pre_merge),
        post_merge: clean(&config.post_merge),
        pre_remove: clean(&config.pre_remove),
    }
}

/// Saves `config` to `.waylode/hooks.json` inside `repo_root` and marks the
/// written text approved. Never modifies competitor config files in place.
pub fn save_worktree_hooks(
    repo_root: &Path,
    config: &WorktreeHooksConfig,
) -> Result<WorktreeHooksPreview, CommandError> {
    save_in(&approval_store()?, repo_root, config)
}

fn save_in(
    store: &Path,
    repo_root: &Path,
    config: &WorktreeHooksConfig,
) -> Result<WorktreeHooksPreview, CommandError> {
    crate::repository_trust::require(repo_root)?;
    let normalized = normalize_config(config);
    validate_config_limits(".waylode/hooks.json", &normalized)?;
    let mut content = serde_json::to_string_pretty(&WaylodeHooksEnvelope {
        worktree: &normalized,
    })
    .map_err(|e| e.to_string())?;
    content.push('\n');
    if content.len() as u64 > MAX_HOOKS_FILE_BYTES {
        return Err(format!(
            "Refusing .waylode/hooks.json: {} bytes is over the {MAX_HOOKS_FILE_BYTES} byte limit",
            content.len()
        )
        .into());
    }
    let dir = repo_root.join(".waylode");
    fs::create_dir_all(&dir).map_err(|e| format!("Cannot create .waylode directory: {e}"))?;
    let target = dir.join("hooks.json");
    if let Ok(meta) = fs::symlink_metadata(&target) {
        if !meta.is_file() {
            return Err("Refusing .waylode/hooks.json: it is not a regular file"
                .to_string()
                .into());
        }
    }
    let staged = dir.join("hooks.json.tmp");
    fs::write(&staged, &content).map_err(|e| format!("Cannot write .waylode/hooks.json: {e}"))?;
    fs::rename(&staged, &target).map_err(|e| format!("Cannot write .waylode/hooks.json: {e}"))?;
    approve_in(store, repo_root, &content)?;
    Ok(WorktreeHooksPreview {
        file: ".waylode/hooks.json".to_string(),
        content,
        config: normalized,
        approved: true,
    })
}

/// Converts the currently detected hooks file (e.g. `conductor.json`,
/// `.conductor/settings.toml`, `.cursor/worktrees.json`, or `.gitpulse/hooks.*`)
/// into `.waylode/hooks.json` and marks it approved, leaving the source file
/// untouched.
pub fn convert_worktree_hooks(repo_root: &Path) -> Result<WorktreeHooksPreview, CommandError> {
    convert_in(&approval_store()?, repo_root)
}

fn convert_in(store: &Path, repo_root: &Path) -> Result<WorktreeHooksPreview, CommandError> {
    crate::repository_trust::require(repo_root)?;
    let loaded = read_hooks_file(repo_root)?
        .ok_or("This repository has no worktree hooks file to convert")?;
    save_in(store, repo_root, &loaded.config)
}

/// The command gate as hooks are handed it: the repository and the argv
/// (program first), like [`crate::engine::worktree`]'s teardown gate.
type HookGate<'a> = &'a dyn Fn(&str, &[&str]) -> Result<(), String>;

/// Runs this repository's `hook_name` commands in `worktree_dir`, if — and
/// only if — the exact hooks file was approved. The one entry point.
///
/// * No file, or nothing listed for the hook: nothing to do, no outcome.
/// * A file that does not parse: an error. Never a fallback.
/// * Not approved (never, or the file changed since): nothing runs and
///   `skipped` says so.
/// * Approved: each command is judged by the harness gate and recorded in the
///   ledger as `sh -c <command>`, then run under a deadline. A refusal stops
///   the list.
pub fn run_repo_hooks(
    repo_root: &Path,
    worktree_dir: &Path,
    hook_name: &str,
    extra_env: &[(&str, &str)],
) -> Result<HookOutcome, CommandError> {
    run_repo_hooks_with(
        &approval_store()?,
        repo_root,
        worktree_dir,
        hook_name,
        extra_env,
        &|repo, argv| crate::harness::guard_command(repo, argv).map(|_| ()),
        HOOK_TIMEOUT,
    )
}

fn run_repo_hooks_with(
    store: &Path,
    repo_root: &Path,
    worktree_dir: &Path,
    hook_name: &str,
    extra_env: &[(&str, &str)],
    gate: HookGate<'_>,
    timeout: std::time::Duration,
) -> Result<HookOutcome, CommandError> {
    let Some(loaded) = read_hooks_file(repo_root)? else {
        return Ok(HookOutcome::default());
    };
    let commands = loaded.config.commands(hook_name)?;
    if commands.iter().all(|c| c.trim().is_empty()) {
        return Ok(HookOutcome::default());
    }
    // Security Gate: Untrusted repositories must NEVER execute hooks.
    crate::repository_trust::require(repo_root)?;
    if !is_approved(store, repo_root, &loaded)? {
        return Ok(HookOutcome {
            results: Vec::new(),
            skipped: Some(format!(
                "{} lists {hook_name} commands that have not been approved, so none ran. \
                 Review and approve the file in the worktree options.",
                loaded.file
            )),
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
    for command in commands.iter().map(|c| c.trim()).filter(|c| !c.is_empty()) {
        let argv = [program[0], program[1], command];
        gate(&repo_text, &argv)
            .map_err(|e| format!("Hook '{hook_name}' command '{command}' was refused: {e}"))?;
    }
    let results = execute_worktree_hooks_within(
        repo_root,
        worktree_dir,
        commands,
        hook_name,
        extra_env,
        timeout,
    )?;
    Ok(HookOutcome {
        results,
        skipped: None,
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
        let preview = preview_in(store.path(), repo.path()).unwrap().unwrap();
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
        preview_in(store, repo).unwrap().unwrap().approved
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
        let err = preview_in(store.path(), repo.path()).unwrap_err();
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
        assert!(loaded.pre_remove.is_empty());
    }

    #[test]
    fn precedence_order_prefers_waylode_then_gitpulse_then_conductor_then_cursor() {
        let temp = tempdir().unwrap();
        let write = |rel: &str, content: &str| {
            let path = temp.path().join(rel);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, content).unwrap();
        };

        write(
            ".cursor/worktrees.json",
            r#"{"setup-worktree":["echo cursor"]}"#,
        );
        let loaded = read_hooks_file(temp.path()).unwrap().unwrap();
        assert_eq!(loaded.file, ".cursor/worktrees.json");
        assert_eq!(loaded.config.post_create, vec!["echo cursor"]);

        write(
            ".conductor/settings.toml",
            "[scripts]\nsetup = \"echo conductor-toml\"\narchive = \"echo archive-toml\"\n",
        );
        let loaded = read_hooks_file(temp.path()).unwrap().unwrap();
        assert_eq!(loaded.file, ".conductor/settings.toml");
        assert_eq!(loaded.config.post_create, vec!["echo conductor-toml"]);
        assert_eq!(loaded.config.pre_remove, vec!["echo archive-toml"]);

        write(
            "conductor.json",
            r#"{"scripts":{"setup":"echo conductor-json","archive":"echo archive-json"}}"#,
        );
        let loaded = read_hooks_file(temp.path()).unwrap().unwrap();
        assert_eq!(loaded.file, "conductor.json");
        assert_eq!(loaded.config.post_create, vec!["echo conductor-json"]);
        assert_eq!(loaded.config.pre_remove, vec!["echo archive-json"]);

        write(
            ".gitpulse/hooks.toml",
            "[worktree]\npost_create = [\"echo gp-toml\"]\npre_remove = [\"echo gp-rm\"]\n",
        );
        let loaded = read_hooks_file(temp.path()).unwrap().unwrap();
        assert_eq!(loaded.file, ".gitpulse/hooks.toml");
        assert_eq!(loaded.config.post_create, vec!["echo gp-toml"]);
        assert_eq!(loaded.config.pre_remove, vec!["echo gp-rm"]);

        write(
            ".gitpulse/hooks.json",
            r#"{"worktree":{"post_create":["echo gp-json"]}}"#,
        );
        let loaded = read_hooks_file(temp.path()).unwrap().unwrap();
        assert_eq!(loaded.file, ".gitpulse/hooks.json");

        write(
            ".waylode/hooks.toml",
            "[worktree]\npost_create = [\"echo wl-toml\"]\n",
        );
        let loaded = read_hooks_file(temp.path()).unwrap().unwrap();
        assert_eq!(loaded.file, ".waylode/hooks.toml");

        write(
            ".waylode/hooks.json",
            r#"{"worktree":{"post_create":["echo wl-json"]}}"#,
        );
        let loaded = read_hooks_file(temp.path()).unwrap().unwrap();
        assert_eq!(loaded.file, ".waylode/hooks.json");
        assert_eq!(loaded.config.post_create, vec!["echo wl-json"]);
    }

    #[test]
    fn malformed_higher_precedence_file_never_falls_back_to_competitor_config() {
        let temp = tempdir().unwrap();
        fs::create_dir_all(temp.path().join(".waylode")).unwrap();
        fs::write(temp.path().join(".waylode/hooks.json"), "{ invalid json").unwrap();
        fs::write(
            temp.path().join("conductor.json"),
            r#"{"scripts":{"setup":"echo ok"}}"#,
        )
        .unwrap();

        let err = read_hooks_file(temp.path()).unwrap_err();
        assert!(
            err.contains("Invalid .waylode/hooks.json"),
            "{err}",
            err = err.message()
        );
    }

    #[test]
    fn cursor_worktrees_selects_platform_specific_override_and_validates_fields() {
        let content = r#"{
            "setup-worktree": ["echo generic"],
            "setup-worktree-unix": ["echo unix-1", "echo unix-2"],
            "setup-worktree-windows": "echo win"
        }"#;
        let unix = parse_cursor_worktrees_for_os(content, false).unwrap();
        assert_eq!(unix.post_create, vec!["echo unix-1", "echo unix-2"]);
        let win = parse_cursor_worktrees_for_os(content, true).unwrap();
        assert_eq!(win.post_create, vec!["echo win"]);

        let fallback =
            parse_cursor_worktrees_for_os(r#"{"setup-worktree":"./scripts/setup.sh"}"#, false)
                .unwrap();
        assert_eq!(fallback.post_create, vec!["./scripts/setup.sh"]);

        assert!(parse_cursor_worktrees_for_os(r#"{"setup-worktree-windows": 42}"#, false).is_err());
    }

    #[test]
    fn save_and_convert_write_waylode_hooks_json_approve_it_and_preserve_competitor_file() {
        let repo = crate::test_support::git_repo();
        let store = tempdir().unwrap();
        let conductor_raw = r#"{"scripts":{"setup":"echo setup","archive":"echo archive"}}"#;
        fs::write(repo.path().join("conductor.json"), conductor_raw).unwrap();

        // Competitor file requires explicit approval before running.
        let before = preview_in(store.path(), repo.path()).unwrap().unwrap();
        assert_eq!(before.file, "conductor.json");
        assert!(!before.approved);
        assert_eq!(before.config.post_create, vec!["echo setup"]);
        assert_eq!(before.config.pre_remove, vec!["echo archive"]);

        // Converting writes .waylode/hooks.json, approves it, and leaves conductor.json untouched.
        let converted = convert_in(store.path(), repo.path()).unwrap();
        assert_eq!(converted.file, ".waylode/hooks.json");
        assert!(converted.approved);
        assert_eq!(converted.config.post_create, vec!["echo setup"]);
        assert_eq!(converted.config.pre_remove, vec!["echo archive"]);
        assert_eq!(
            fs::read_to_string(repo.path().join("conductor.json")).unwrap(),
            conductor_raw
        );

        let after = preview_in(store.path(), repo.path()).unwrap().unwrap();
        assert_eq!(after.file, ".waylode/hooks.json");
        assert!(after.approved);

        // Editing the saved file on disk invalidates approval.
        fs::write(
            repo.path().join(".waylode/hooks.json"),
            format!("{} ", converted.content),
        )
        .unwrap();
        let edited = preview_in(store.path(), repo.path()).unwrap().unwrap();
        assert!(!edited.approved);
    }
}
