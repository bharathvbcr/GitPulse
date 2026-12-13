//! One-time importer for Conductor and Cursor worktree hook configurations.
//!
//! Competitor files are NEVER executed directly at runtime. Instead,
//! [`detect_competitor_hooks`] inspects known files (`conductor.json`,
//! `.conductor/settings.toml`, `.conductor/settings.local.toml`, and
//! `.cursor/worktrees.json`) and generates a side-by-side preview of the
//! canonical `.waylode/hooks.json`. [`import_competitor_hooks`] writes
//! `.waylode/hooks.json` (refusing to overwrite an existing file unless
//! explicitly confirmed) and optionally records byte-for-byte approval.

#[cfg(test)]
use crate::engine::worktree_hooks::save_in;
use crate::engine::worktree_hooks::{
    parse_toml_strings, save_worktree_hooks, WorktreeHooksConfig, WorktreeHooksPreview,
    CANONICAL_HOOKS_REL, MAX_HOOKS_FILE_BYTES,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

/// Known competitor hook config files, in detection order.
const COMPETITOR_SOURCES: &[(&str, &str)] = &[
    ("conductor", "conductor.json"),
    ("conductor", ".conductor/settings.toml"),
    ("conductor", ".conductor/settings.local.toml"),
    ("cursor", ".cursor/worktrees.json"),
];

/// A detected competitor worktree configuration and its converted `.waylode/hooks.json` preview.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompetitorHooksCandidate {
    /// Competitor tool identifier: `"conductor"` or `"cursor"`.
    pub source: String,
    /// Repository-relative path to the detected competitor file.
    pub source_file: String,
    /// Raw contents of the competitor file for side-by-side preview.
    pub source_content: String,
    /// Generated canonical `.waylode/hooks.json` text that import will write.
    pub converted_content: String,
    /// Parsed Waylode hook commands.
    pub config: WorktreeHooksConfig,
    /// Non-fatal notes about unmapped keys (e.g. Conductor `scripts.run`).
    pub warnings: Vec<String>,
    /// True when `.waylode/hooks.json` already exists and requires explicit overwrite confirmation.
    pub target_exists: bool,
}

/// Scans `repo_root` for known Conductor and Cursor worktree configuration files
/// and returns conversion previews without modifying any files on disk.
pub fn detect_competitor_hooks(
    repo_root: &Path,
) -> Result<Vec<CompetitorHooksCandidate>, CommandError> {
    let target_exists = fs::symlink_metadata(repo_root.join(CANONICAL_HOOKS_REL)).is_ok();
    let mut candidates = Vec::new();

    for &(source, rel_path) in COMPETITOR_SOURCES {
        let Some(raw) = read_competitor_file(repo_root, rel_path)? else {
            continue;
        };
        let (config, warnings) = match convert_competitor_content(source, rel_path, &raw) {
            Ok(parsed) => parsed,
            Err(_) => continue,
        };
        let normalized = config.normalized();
        let has_commands = !normalized.post_create.is_empty()
            || !normalized.pre_merge.is_empty()
            || !normalized.post_merge.is_empty()
            || !normalized.pre_remove.is_empty();
        if !has_commands && warnings.is_empty() {
            continue;
        }
        let converted_content = normalized.to_canonical_json()?;
        candidates.push(CompetitorHooksCandidate {
            source: source.to_string(),
            source_file: rel_path.to_string(),
            source_content: raw,
            converted_content,
            config: normalized,
            warnings,
            target_exists,
        });
    }

    Ok(candidates)
}

/// Imports a single competitor hooks file into `.waylode/hooks.json`.
///
/// Enforces repository trust, validates `source_file` against the fixed
/// allowlist of competitor paths, refuses to overwrite an existing
/// `.waylode/hooks.json` unless `overwrite` is true, and records byte-for-byte
/// approval when `approve` is true.
pub fn import_competitor_hooks(
    repo_root: &Path,
    source_file: &str,
    overwrite: bool,
    approve: bool,
) -> Result<WorktreeHooksPreview, CommandError> {
    let (source, rel_path) = resolve_allowed_source(source_file)?;
    crate::repository_trust::require(repo_root)?;
    refuse_overwrite_if_needed(repo_root, overwrite)?;
    let raw = read_competitor_file(repo_root, rel_path)?
        .ok_or_else(|| format!("Competitor hooks file {rel_path} was not found"))?;
    let (config, _) = convert_competitor_content(source, rel_path, &raw)?;
    save_worktree_hooks(repo_root, &config, approve)
}

#[cfg(test)]
fn import_competitor_hooks_in(
    store: &Path,
    repo_root: &Path,
    source_file: &str,
    overwrite: bool,
    approve: bool,
) -> Result<WorktreeHooksPreview, CommandError> {
    let (source, rel_path) = resolve_allowed_source(source_file)?;
    crate::repository_trust::require(repo_root)?;
    refuse_overwrite_if_needed(repo_root, overwrite)?;
    let raw = read_competitor_file(repo_root, rel_path)?
        .ok_or_else(|| format!("Competitor hooks file {rel_path} was not found"))?;
    let (config, _) = convert_competitor_content(source, rel_path, &raw)?;
    save_in(store, repo_root, &config, approve)
}

fn resolve_allowed_source(source_file: &str) -> Result<(&'static str, &'static str), CommandError> {
    COMPETITOR_SOURCES
        .iter()
        .copied()
        .find(|&(_, rel)| rel == source_file)
        .ok_or_else(|| format!("Unsupported competitor hooks file '{source_file}'").into())
}

fn refuse_overwrite_if_needed(repo_root: &Path, overwrite: bool) -> Result<(), CommandError> {
    if !overwrite && fs::symlink_metadata(repo_root.join(CANONICAL_HOOKS_REL)).is_ok() {
        return Err(format!(
            "{CANONICAL_HOOKS_REL} already exists; confirm overwrite before importing"
        )
        .into());
    }
    Ok(())
}

fn read_competitor_file(repo_root: &Path, rel_path: &str) -> Result<Option<String>, CommandError> {
    let path = repo_root.join(rel_path);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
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
    let content = fs::read_to_string(&path).map_err(|e| format!("Cannot read {rel_path}: {e}"))?;
    Ok(Some(content))
}

fn convert_competitor_content(
    source: &str,
    rel_path: &str,
    content: &str,
) -> Result<(WorktreeHooksConfig, Vec<String>), CommandError> {
    match (source, rel_path.ends_with(".toml")) {
        ("conductor", false) => parse_conductor_json(content)
            .map_err(|e| e.wrap(|m| format!("Invalid {rel_path}: {m}"))),
        ("conductor", true) => parse_conductor_toml(content)
            .map_err(|e| e.wrap(|m| format!("Invalid {rel_path}: {m}"))),
        ("cursor", _) => parse_cursor_worktrees_json(content)
            .map_err(|e| e.wrap(|m| format!("Invalid {rel_path}: {m}"))),
        _ => Err(format!("Unsupported competitor source '{source}'").into()),
    }
}

/// Extracts a string or array of strings from a JSON value.
fn json_command_list(value: &serde_json::Value) -> Result<Vec<String>, CommandError> {
    match value {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(Vec::new())
            } else {
                Ok(vec![trimmed.to_string()])
            }
        }
        serde_json::Value::Array(items) => {
            let mut out = Vec::new();
            for item in items {
                let s = item
                    .as_str()
                    .ok_or("expected string command in array")?
                    .trim();
                if !s.is_empty() {
                    out.push(s.to_string());
                }
            }
            Ok(out)
        }
        serde_json::Value::Null => Ok(Vec::new()),
        _ => Err("expected a string or array of strings".into()),
    }
}

/// Translates Conductor's `conductor.json`:
/// - `scripts.setup` -> `post_create`
/// - `scripts.archive` -> `pre_remove`
/// - `scripts.run` -> warning (dev server script, not a lifecycle hook)
fn parse_conductor_json(content: &str) -> Result<(WorktreeHooksConfig, Vec<String>), CommandError> {
    let value: serde_json::Value = serde_json::from_str(content).map_err(|e| e.to_string())?;
    let root = value.as_object().ok_or("expected a JSON object")?;
    let scripts = match root.get("scripts") {
        Some(serde_json::Value::Object(obj)) => obj,
        Some(_) => return Err("expected 'scripts' to be a JSON object".into()),
        None => root,
    };

    let mut cfg = WorktreeHooksConfig::default();
    let mut warnings = Vec::new();

    if let Some(setup) = scripts.get("setup") {
        cfg.post_create = json_command_list(setup)?;
    }
    if let Some(archive) = scripts.get("archive") {
        cfg.pre_remove = json_command_list(archive)?;
    }
    if let Some(run) = scripts.get("run") {
        if !json_command_list(run)?.is_empty() {
            warnings.push(
                "Conductor 'scripts.run' is a dev-server command and was not imported as a lifecycle hook."
                    .to_string(),
            );
        }
    }

    Ok((cfg, warnings))
}

/// Translates Conductor's `.conductor/settings.toml` and `.conductor/settings.local.toml`.
///
/// Supports `[scripts]` (or top-level) `setup`, `archive`, and `run` keys as
/// single-line strings or one-line string arrays.
fn parse_conductor_toml(content: &str) -> Result<(WorktreeHooksConfig, Vec<String>), CommandError> {
    let mut cfg = WorktreeHooksConfig::default();
    let mut warnings = Vec::new();
    let mut current_section = "";

    for (index, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') || trimmed.is_empty() {
            continue;
        }
        if let Some(section) = trimmed
            .strip_prefix('[')
            .and_then(|l| l.strip_suffix(']'))
            .filter(|_| !trimmed.contains('='))
        {
            current_section = section.trim();
            continue;
        }
        if current_section != "scripts" && !current_section.is_empty() {
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            return Err(format!("line {}: expected key = value", index + 1).into());
        };
        let key = key.trim();
        if !matches!(key, "setup" | "archive" | "run") {
            continue;
        }
        let items = parse_toml_strings(val.trim())
            .map_err(|e| e.wrap(|m| format!("line {}: {key}: {m}", index + 1)))?;
        match key {
            "setup" => cfg.post_create = items,
            "archive" => cfg.pre_remove = items,
            "run" if !items.is_empty() => {
                warnings.push(
                    "Conductor 'scripts.run' is a dev-server command and was not imported as a lifecycle hook."
                        .to_string(),
                );
            }
            _ => {}
        }
    }

    Ok((cfg, warnings))
}

/// Translates Cursor's `.cursor/worktrees.json`:
/// - Prefers OS-specific `setup-worktree-unix` (or `setup-worktree-windows` on Windows),
///   falling back to `setup-worktree`.
/// - Maps commands directly to `post_create` (`$ROOT_WORKTREE_PATH` is exported at runtime).
fn parse_cursor_worktrees_json(
    content: &str,
) -> Result<(WorktreeHooksConfig, Vec<String>), CommandError> {
    let value: serde_json::Value = serde_json::from_str(content).map_err(|e| e.to_string())?;
    let root = value.as_object().ok_or("expected a JSON object")?;

    let mut cfg = WorktreeHooksConfig::default();
    let mut warnings = Vec::new();

    let (preferred_key, other_os_key) = if cfg!(target_os = "windows") {
        ("setup-worktree-windows", "setup-worktree-unix")
    } else {
        ("setup-worktree-unix", "setup-worktree-windows")
    };

    if let Some(os_specific) = root.get(preferred_key) {
        cfg.post_create = json_command_list(os_specific)?;
    } else if let Some(generic) = root.get("setup-worktree") {
        cfg.post_create = json_command_list(generic)?;
    }

    if let Some(other) = root.get(other_os_key) {
        if !json_command_list(other)?.is_empty() {
            warnings.push(format!(
                "Cursor '{other_os_key}' targets another OS and was not imported on this platform."
            ));
        }
    }

    Ok((cfg, warnings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn detects_and_converts_conductor_json_with_run_warning() {
        let repo = crate::test_support::git_repo();
        fs::write(
            repo.path().join("conductor.json"),
            r#"{
  "scripts": {
    "setup": "npm install && cp $ROOT_WORKTREE_PATH/.env .env",
    "run": "npm run dev",
    "archive": "rm -rf .next"
  }
}"#,
        )
        .unwrap();

        let candidates = detect_competitor_hooks(repo.path()).unwrap();
        assert_eq!(candidates.len(), 1);
        let c = &candidates[0];
        assert_eq!(c.source, "conductor");
        assert_eq!(c.source_file, "conductor.json");
        assert!(!c.target_exists);
        assert_eq!(
            c.config.post_create,
            vec!["npm install && cp $ROOT_WORKTREE_PATH/.env .env"]
        );
        assert_eq!(c.config.pre_remove, vec!["rm -rf .next"]);
        assert_eq!(c.warnings.len(), 1);
        assert!(c.warnings[0].contains("scripts.run"));
        assert!(c.converted_content.contains("\"post_create\""));
        assert!(c.converted_content.contains("\"pre_remove\""));
    }

    #[test]
    fn detects_and_converts_conductor_toml_and_local_toml() {
        let repo = crate::test_support::git_repo();
        let dot_conductor = repo.path().join(".conductor");
        fs::create_dir_all(&dot_conductor).unwrap();
        fs::write(
            dot_conductor.join("settings.toml"),
            "[scripts]\nsetup = [\"bun install\", \"bun run codegen\"]\narchive = \"rm -rf dist\"\n",
        )
        .unwrap();
        fs::write(
            dot_conductor.join("settings.local.toml"),
            "[scripts]\nsetup = \"cp ../.env.local .env.local\"\n",
        )
        .unwrap();

        let candidates = detect_competitor_hooks(repo.path()).unwrap();
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].source_file, ".conductor/settings.toml");
        assert_eq!(
            candidates[0].config.post_create,
            vec!["bun install", "bun run codegen"]
        );
        assert_eq!(candidates[0].config.pre_remove, vec!["rm -rf dist"]);
        assert_eq!(candidates[1].source_file, ".conductor/settings.local.toml");
        assert_eq!(
            candidates[1].config.post_create,
            vec!["cp ../.env.local .env.local"]
        );
    }

    #[test]
    fn detects_and_converts_cursor_worktrees_json() {
        let repo = crate::test_support::git_repo();
        let dot_cursor = repo.path().join(".cursor");
        fs::create_dir_all(&dot_cursor).unwrap();
        fs::write(
            dot_cursor.join("worktrees.json"),
            r#"{
  "setup-worktree": [
    "npm ci",
    "cp $ROOT_WORKTREE_PATH/.env .env"
  ],
  "setup-worktree-windows": [
    "copy %ROOT_WORKTREE_PATH%\\.env .env"
  ]
}"#,
        )
        .unwrap();

        let candidates = detect_competitor_hooks(repo.path()).unwrap();
        assert_eq!(candidates.len(), 1);
        let c = &candidates[0];
        assert_eq!(c.source, "cursor");
        assert_eq!(c.source_file, ".cursor/worktrees.json");
        #[cfg(not(target_os = "windows"))]
        {
            assert_eq!(
                c.config.post_create,
                vec!["npm ci", "cp $ROOT_WORKTREE_PATH/.env .env"]
            );
            assert_eq!(c.warnings.len(), 1);
            assert!(c.warnings[0].contains("setup-worktree-windows"));
        }
    }

    #[test]
    fn import_writes_waylode_hooks_approves_and_guards_against_overwrite() {
        let repo = crate::test_support::git_repo();
        let store = tempdir().unwrap();
        fs::write(
            repo.path().join("conductor.json"),
            r#"{"scripts":{"setup":"echo imported","archive":"echo cleanup"}}"#,
        )
        .unwrap();

        let preview =
            import_competitor_hooks_in(store.path(), repo.path(), "conductor.json", false, true)
                .unwrap();
        assert_eq!(preview.file, ".waylode/hooks.json");
        assert!(preview.approved);
        assert_eq!(preview.config.post_create, vec!["echo imported"]);
        assert_eq!(preview.config.pre_remove, vec!["echo cleanup"]);
        assert!(repo.path().join(".waylode/hooks.json").is_file());

        // Second import without overwrite must fail.
        let err =
            import_competitor_hooks_in(store.path(), repo.path(), "conductor.json", false, true)
                .unwrap_err();
        assert!(err.contains("already exists"), "{err}", err = err.message());

        // With overwrite=true it succeeds.
        let overwritten =
            import_competitor_hooks_in(store.path(), repo.path(), "conductor.json", true, true)
                .unwrap();
        assert!(overwritten.approved);
    }

    #[test]
    fn import_rejects_path_traversal_or_unknown_source() {
        let repo = crate::test_support::git_repo();
        let store = tempdir().unwrap();
        let err =
            import_competitor_hooks_in(store.path(), repo.path(), "../outside.json", false, true)
                .unwrap_err();
        assert!(
            err.contains("Unsupported competitor hooks file"),
            "{err}",
            err = err.message()
        );
    }
}
