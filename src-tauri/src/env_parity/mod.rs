//! Environment file parity scanning and safe masked `.env` editing across
//! Git worktrees.
//!
//! Security and honesty invariants:
//! - [`scan_env_parity`] NEVER returns plaintext secret values; scan payloads
//!   carry only key names, line numbers, parity statuses, `.gitignore` status,
//!   and structural diagnostics.
//! - [`reveal_env_value`] returns the plaintext value for ONE requested key at
//!   a time on explicit user action.
//! - All file reads and writes reject symlinks, path traversal, and paths that
//!   resolve outside the authenticated worktree root.
//! - File writes are atomic (sibling temporary file + `sync_all` + `rename`)
//!   and preserve file permissions, comments, blank lines, and quoting.
//! - Unreadable files, malformed lines, and failed Git ignore checks are
//!   reported explicitly as unverified rather than clean.

pub mod gitignore;
pub mod parser;

use crate::engine::git_cli::{validate_repo, validate_repo_git_safe};
use crate::engine::worktree::{
    list_worktrees_scanned, resolve_worktree_family, resolve_worktree_family_git_safe, ScanDepth,
};
use crate::ipc_error::CommandError;
use gitignore::{check_gitignore_statuses, GitIgnoreStatus};
use parser::{is_valid_key, DotenvDocument};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_ENV_FILE_BYTES: u64 = 1024 * 1024; // 1 MiB

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParityStatus {
    Matched,
    Missing,
    Extra,
    Empty,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MalformedLine {
    pub line_number: u32,
    pub reason: String,
}

/// One key entry in an `.env*` file parity report.
/// Deliberately has NO value field so scan payloads can never leak secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvKeyEntry {
    pub key: String,
    pub line_number: Option<u32>,
    pub status: ParityStatus,
    pub in_template: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvFileParity {
    pub relative_path: String,
    pub is_template: bool,
    pub gitignore_status: GitIgnoreStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gitignore_error: Option<String>,
    pub keys: Vec<EnvKeyEntry>,
    pub matched_count: usize,
    pub missing_count: usize,
    pub extra_count: usize,
    pub empty_count: usize,
    pub malformed_lines: Vec<MalformedLine>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_error: Option<String>,
    pub unverified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeEnvSummary {
    pub worktree_path: String,
    pub name: String,
    pub branch: Option<String>,
    pub is_main: bool,
    pub template_file: Option<String>,
    pub template_from_main: bool,
    pub files: Vec<EnvFileParity>,
    pub missing_total: usize,
    pub extra_total: usize,
    pub empty_total: usize,
    pub unignored_count: usize,
    pub tracked_count: usize,
    pub unverified_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scan_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvParityReport {
    pub repo_path: String,
    pub scanned_at_ms: u64,
    pub worktrees: Vec<WorktreeEnvSummary>,
}

/// Returned ONLY by [`reveal_env_value`] for a single explicitly requested key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevealedEnvValue {
    pub worktree_path: String,
    pub relative_path: String,
    pub key: String,
    pub line_number: Option<u32>,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvUpdateResult {
    pub worktree_path: String,
    pub relative_path: String,
    pub key: String,
    pub updated_existing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvSyncResult {
    pub worktree_path: String,
    pub relative_path: String,
    pub added_keys: Vec<String>,
}

/// Classifies whether a filename is an environment template file using the same
/// conventions as `crate::leak_scan::worktree_include::is_safe_template_filename`.
pub fn is_template_filename(filename: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        ".env.example"
            | ".env.sample"
            | ".env.template"
            | ".env.dist"
            | "env.example"
            | "env.sample"
    ) || (is_dotenv_filename(&lower)
        && (lower.ends_with(".example")
            || lower.ends_with(".sample")
            || lower.ends_with(".template")))
}

/// True when `filename` is a dotenv file or dotenv template file.
pub fn is_dotenv_filename(filename: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    lower == ".env"
        || lower.starts_with(".env.")
        || matches!(lower.as_str(), "env.example" | "env.sample")
}

/// Template preference order (lower is higher priority).
fn template_priority(filename: &str) -> u8 {
    match filename.to_ascii_lowercase().as_str() {
        ".env.example" => 0,
        ".env.template" => 1,
        ".env.sample" => 2,
        ".env.dist" => 3,
        "env.example" => 4,
        "env.sample" => 5,
        _ => 10,
    }
}

/// Scans the main checkout and all linked worktrees for `.env*` files, compares
/// keys against the repository template (`.env.example` / `.env.template` / etc.),
/// and verifies live `.gitignore` status with Git. Never returns plaintext values.
pub fn scan_env_parity(repo_path: &str) -> Result<EnvParityReport, CommandError> {
    let canonical_repo = validate_repo_git_safe(repo_path)?;
    let worktrees = list_worktrees_scanned(&canonical_repo.to_string_lossy(), ScanDepth::Listing)?;

    let mut non_bare: Vec<_> = worktrees.into_iter().filter(|wt| !wt.is_bare).collect();
    // Ensure main worktree is first so we can derive fallback template keys from it.
    non_bare.sort_by_key(|wt| (!wt.is_main, wt.name.clone()));

    let mut main_template: Option<(String, Vec<String>)> = None;
    let mut summaries = Vec::with_capacity(non_bare.len());

    for wt in non_bare {
        let wt_root = PathBuf::from(&wt.path);
        let summary = scan_single_worktree(
            &wt_root,
            &wt.name,
            wt.branch.clone(),
            wt.is_main,
            main_template.as_ref(),
        );
        if wt.is_main {
            if let Some(ref tpl_name) = summary.template_file {
                if let Some(tpl_file) = summary.files.iter().find(|f| &f.relative_path == tpl_name)
                {
                    if tpl_file.read_error.is_none() {
                        let keys: Vec<String> =
                            tpl_file.keys.iter().map(|k| k.key.clone()).collect();
                        main_template = Some((tpl_name.clone(), keys));
                    }
                }
            }
        }
        summaries.push(summary);
    }

    let scanned_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    Ok(EnvParityReport {
        repo_path: canonical_repo.to_string_lossy().into_owned(),
        scanned_at_ms,
        worktrees: summaries,
    })
}

fn scan_single_worktree(
    wt_root: &Path,
    name: &str,
    branch: Option<String>,
    is_main: bool,
    main_template: Option<&(String, Vec<String>)>,
) -> WorktreeEnvSummary {
    let wt_path_str = wt_root.to_string_lossy().into_owned();
    let entries = match fs::read_dir(wt_root) {
        Ok(rd) => rd,
        Err(err) => {
            return WorktreeEnvSummary {
                worktree_path: wt_path_str,
                name: name.to_string(),
                branch,
                is_main,
                template_file: None,
                template_from_main: false,
                files: Vec::new(),
                missing_total: 0,
                extra_total: 0,
                empty_total: 0,
                unignored_count: 0,
                tracked_count: 0,
                unverified_count: 1,
                scan_error: Some(format!("Cannot read worktree directory: {err}")),
            };
        }
    };

    let mut discovered: Vec<(String, bool)> = Vec::new();
    for entry in entries.flatten() {
        let fname = entry.file_name().to_string_lossy().into_owned();
        if !is_dotenv_filename(&fname) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            discovered.push((fname, false));
            continue;
        };
        if meta.is_dir() {
            continue;
        }
        discovered.push((fname, meta.file_type().is_symlink()));
    }

    discovered.sort_by(|a, b| a.0.cmp(&b.0));

    let rel_paths: Vec<String> = discovered.iter().map(|(f, _)| f.clone()).collect();
    let git_status = check_gitignore_statuses(wt_root, &rel_paths);

    // Parse all discovered files first so we can select the best template file.
    let mut parsed_docs: HashMap<String, Result<DotenvDocument, String>> = HashMap::new();
    let mut template_candidates: Vec<String> = Vec::new();

    for (rel, is_symlink) in &discovered {
        if is_template_filename(rel) {
            template_candidates.push(rel.clone());
        }
        if *is_symlink {
            parsed_docs.insert(
                rel.clone(),
                Err("Refusing to read symlinked .env file".to_string()),
            );
            continue;
        }
        let target = wt_root.join(rel);
        parsed_docs.insert(rel.clone(), read_and_parse_env_file(&target));
    }

    template_candidates.sort_by_key(|f| (template_priority(f), f.clone()));
    let local_template = template_candidates
        .into_iter()
        .find(|cand| matches!(parsed_docs.get(cand), Some(Ok(_))));

    let (template_file, template_from_main, template_keys): (Option<String>, bool, Vec<String>) =
        if let Some(tpl_name) = local_template {
            let keys = match parsed_docs.get(&tpl_name) {
                Some(Ok(doc)) => doc.summary_keys().into_iter().map(|(k, _, _)| k).collect(),
                _ => Vec::new(),
            };
            (Some(tpl_name), false, keys)
        } else if let Some((main_tpl_name, main_keys)) = main_template {
            (Some(main_tpl_name.clone()), true, main_keys.clone())
        } else {
            (None, false, Vec::new())
        };

    let mut files = Vec::with_capacity(discovered.len());
    for (rel, _) in &discovered {
        let is_tpl = is_template_filename(rel);
        let gi_status = git_status
            .statuses
            .get(rel)
            .copied()
            .unwrap_or(GitIgnoreStatus::Unverified);
        let gi_error = if gi_status == GitIgnoreStatus::Unverified {
            git_status.error.clone()
        } else {
            None
        };

        let file_parity = match parsed_docs.get(rel) {
            Some(Ok(doc)) => {
                build_file_parity(rel, is_tpl, gi_status, gi_error, doc, &template_keys)
            }
            Some(Err(err)) => EnvFileParity {
                relative_path: rel.clone(),
                is_template: is_tpl,
                gitignore_status: gi_status,
                gitignore_error: gi_error,
                keys: Vec::new(),
                matched_count: 0,
                missing_count: 0,
                extra_count: 0,
                empty_count: 0,
                malformed_lines: Vec::new(),
                read_error: Some(err.clone()),
                unverified: true,
            },
            None => continue,
        };
        files.push(file_parity);
    }

    // Sort non-template files first (so `.env` / `.env.local` lead), templates after.
    files.sort_by_key(|f| (f.is_template, f.relative_path.clone()));

    let mut missing_total = 0;
    let mut extra_total = 0;
    let mut empty_total = 0;
    let mut unignored_count = 0;
    let mut tracked_count = 0;
    let mut unverified_count = 0;

    for f in &files {
        if !f.is_template {
            missing_total += f.missing_count;
            extra_total += f.extra_count;
            empty_total += f.empty_count;
            match f.gitignore_status {
                GitIgnoreStatus::Unignored => unignored_count += 1,
                GitIgnoreStatus::Tracked => tracked_count += 1,
                GitIgnoreStatus::Unverified => {}
                GitIgnoreStatus::Ignored => {}
            }
        }
        if f.unverified {
            unverified_count += 1;
        }
    }

    WorktreeEnvSummary {
        worktree_path: wt_path_str,
        name: name.to_string(),
        branch,
        is_main,
        template_file,
        template_from_main,
        files,
        missing_total,
        extra_total,
        empty_total,
        unignored_count,
        tracked_count,
        unverified_count,
        scan_error: None,
    }
}

fn build_file_parity(
    relative_path: &str,
    is_template: bool,
    gitignore_status: GitIgnoreStatus,
    gitignore_error: Option<String>,
    doc: &DotenvDocument,
    template_keys: &[String],
) -> EnvFileParity {
    let summary = doc.summary_keys();
    let malformed_lines: Vec<MalformedLine> = doc
        .malformed_lines()
        .into_iter()
        .map(|(line_number, reason)| MalformedLine {
            line_number,
            reason,
        })
        .collect();

    let template_set: HashSet<&str> = template_keys.iter().map(String::as_str).collect();
    let mut keys = Vec::new();
    let mut matched_count = 0;
    let mut missing_count = 0;
    let mut extra_count = 0;
    let mut empty_count = 0;

    if is_template {
        for (key, line_no, is_empty) in summary {
            let status = if is_empty {
                empty_count += 1;
                ParityStatus::Empty
            } else {
                matched_count += 1;
                ParityStatus::Matched
            };
            keys.push(EnvKeyEntry {
                key,
                line_number: Some(line_no),
                status,
                in_template: true,
            });
        }
    } else {
        let mut present_map: HashMap<&str, (u32, bool)> = HashMap::new();
        for (k, line_no, is_empty) in &summary {
            present_map.insert(k.as_str(), (*line_no, *is_empty));
        }

        // First emit template keys in template order so missing keys stand out clearly.
        for tpl_key in template_keys {
            if let Some(&(line_no, is_empty)) = present_map.get(tpl_key.as_str()) {
                let status = if is_empty {
                    empty_count += 1;
                    ParityStatus::Empty
                } else {
                    matched_count += 1;
                    ParityStatus::Matched
                };
                keys.push(EnvKeyEntry {
                    key: tpl_key.clone(),
                    line_number: Some(line_no),
                    status,
                    in_template: true,
                });
            } else {
                missing_count += 1;
                keys.push(EnvKeyEntry {
                    key: tpl_key.clone(),
                    line_number: None,
                    status: ParityStatus::Missing,
                    in_template: true,
                });
            }
        }

        // Then emit extra keys not in the template.
        for (key, line_no, is_empty) in summary {
            if !template_set.contains(key.as_str()) {
                let status = if is_empty {
                    empty_count += 1;
                    ParityStatus::Empty
                } else {
                    extra_count += 1;
                    ParityStatus::Extra
                };
                keys.push(EnvKeyEntry {
                    key,
                    line_number: Some(line_no),
                    status,
                    in_template: false,
                });
            }
        }
    }

    let unverified = gitignore_status == GitIgnoreStatus::Unverified || !malformed_lines.is_empty();

    EnvFileParity {
        relative_path: relative_path.to_string(),
        is_template,
        gitignore_status,
        gitignore_error,
        keys,
        matched_count,
        missing_count,
        extra_count,
        empty_count,
        malformed_lines,
        read_error: None,
        unverified,
    }
}

fn read_and_parse_env_file(path: &Path) -> Result<DotenvDocument, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("Cannot inspect file: {e}"))?;
    if meta.file_type().is_symlink() {
        return Err("Refusing to read symlinked .env file".into());
    }
    if !meta.is_file() {
        return Err("Target path is not a regular file".into());
    }
    if meta.len() > MAX_ENV_FILE_BYTES {
        return Err(format!(
            "File exceeds {} byte safety limit",
            MAX_ENV_FILE_BYTES
        ));
    }
    let content =
        fs::read_to_string(path).map_err(|e| format!("Cannot read file as UTF-8: {e}"))?;
    Ok(DotenvDocument::parse(&content))
}

/// Validates and resolves `relative_path` strictly inside `worktree_root`,
/// rejecting traversal, absolute paths, non-dotenv filenames, and any symlink
/// along the path.
pub fn resolve_safe_env_path(
    worktree_root: &Path,
    relative_path: &str,
) -> Result<PathBuf, CommandError> {
    if relative_path.is_empty()
        || relative_path.contains('\0')
        || relative_path.chars().any(|c| c.is_control())
    {
        return Err("Invalid .env file path".into());
    }

    let rel = Path::new(relative_path);
    if rel.is_absolute() {
        return Err("Environment file path must be relative to the worktree root".into());
    }

    let mut clean_components = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => clean_components.push(part),
            _ => {
                return Err(
                    "Environment file path must not contain parent traversal or root prefixes"
                        .into(),
                );
            }
        }
    }
    if clean_components.is_empty() {
        return Err("Invalid .env file path".into());
    }

    let filename = clean_components
        .last()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    if !is_dotenv_filename(&filename) {
        return Err(format!("Refusing to access non-dotenv file '{}'", filename).into());
    }

    let canonical_root = worktree_root
        .canonicalize()
        .map_err(|e| format!("Cannot resolve worktree root: {e}"))?;

    // Walk every component from canonical_root and reject any symlink.
    let mut current = canonical_root.clone();
    for part in &clean_components {
        current.push(part);
        let meta = fs::symlink_metadata(&current)
            .map_err(|e| format!("Cannot access '{}': {e}", relative_path))?;
        if meta.file_type().is_symlink() {
            return Err(format!("Refusing to traverse symlink at '{}'", relative_path).into());
        }
    }

    let canonical_target = current
        .canonicalize()
        .map_err(|e| format!("Cannot resolve '{}': {e}", relative_path))?;
    if !canonical_target.starts_with(&canonical_root) {
        return Err("Resolved path escapes worktree root".into());
    }
    if !canonical_target.is_file() {
        return Err(format!("'{}' is not a regular file", relative_path).into());
    }

    Ok(canonical_target)
}

/// Atomically writes `content` to `target` using a sibling temporary file and
/// `fs::rename`, preserving the existing file's permissions.
pub fn write_file_atomic_preserving_permissions(
    target: &Path,
    content: &str,
) -> Result<(), CommandError> {
    let parent = target
        .parent()
        .ok_or_else(|| CommandError::plain("Target file has no parent directory"))?;
    let existing_meta = fs::symlink_metadata(target)
        .map_err(|e| format!("Cannot inspect target file before write: {e}"))?;
    if existing_meta.file_type().is_symlink() {
        return Err("Refusing to write to a symlinked .env file".into());
    }
    let original_permissions = existing_meta.permissions();

    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let mut tmp_path = None;
    let mut tmp_file = None;
    for attempt in 0..32u32 {
        let candidate = parent.join(format!(".env-atomic-{pid}-{nanos}-{attempt}.tmp"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(file) => {
                tmp_path = Some(candidate);
                tmp_file = Some(file);
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(format!("Failed to create temporary file: {err}").into());
            }
        }
    }

    let (Some(tmp_path), Some(mut file)) = (tmp_path, tmp_file) else {
        return Err("Failed to allocate unique temporary file for atomic write".into());
    };

    let write_result = (|| -> Result<(), CommandError> {
        file.write_all(content.as_bytes())
            .map_err(|e| format!("Failed writing temporary file: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("Failed syncing temporary file: {e}"))?;
        drop(file);
        fs::set_permissions(&tmp_path, original_permissions)
            .map_err(|e| format!("Failed preserving file permissions: {e}"))?;
        fs::rename(&tmp_path, target)
            .map_err(|e| format!("Failed atomically replacing .env file: {e}"))?;
        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_result
}

/// Reveals the plaintext value for a single key in an authenticated worktree's `.env*` file.
pub fn reveal_env_value(
    repo_path: &str,
    worktree_path: &str,
    relative_path: &str,
    key: &str,
) -> Result<RevealedEnvValue, CommandError> {
    if !is_valid_key(key) {
        return Err("Invalid environment variable name".into());
    }
    let family = resolve_worktree_family_git_safe(repo_path, worktree_path)?;
    let target = resolve_safe_env_path(&family.worktree, relative_path)?;
    let doc = read_and_parse_env_file(&target).map_err(CommandError::plain)?;

    let (line_number, value) = match doc.get_value(key) {
        Some((line_no, val)) => (Some(line_no), val.to_string()),
        None => (None, String::new()),
    };

    Ok(RevealedEnvValue {
        worktree_path: family.worktree.to_string_lossy().into_owned(),
        relative_path: relative_path.to_string(),
        key: key.to_string(),
        line_number,
        value,
    })
}

/// Updates (or appends) a single key's value atomically in an authenticated worktree's `.env*` file.
pub fn update_env_entry(
    repo_path: &str,
    worktree_path: &str,
    relative_path: &str,
    key: &str,
    new_value: &str,
) -> Result<EnvUpdateResult, CommandError> {
    if !is_valid_key(key) {
        return Err("Invalid environment variable name".into());
    }
    let _ = validate_repo(repo_path)?;
    let family = resolve_worktree_family(repo_path, worktree_path)?;
    let target = resolve_safe_env_path(&family.worktree, relative_path)?;
    let mut doc = read_and_parse_env_file(&target).map_err(CommandError::plain)?;

    let updated_existing = doc.upsert_value(key, new_value);
    let serialized = doc.serialize();
    write_file_atomic_preserving_permissions(&target, &serialized)?;

    Ok(EnvUpdateResult {
        worktree_path: family.worktree.to_string_lossy().into_owned(),
        relative_path: relative_path.to_string(),
        key: key.to_string(),
        updated_existing,
    })
}

/// Appends missing template keys as empty `KEY=` placeholders to an authenticated
/// worktree's `.env*` file while preserving comments and existing entries.
pub fn sync_missing_env_keys(
    repo_path: &str,
    worktree_path: &str,
    relative_path: &str,
    explicit_keys: Option<Vec<String>>,
) -> Result<EnvSyncResult, CommandError> {
    let _ = validate_repo(repo_path)?;
    let family = resolve_worktree_family(repo_path, worktree_path)?;
    let target = resolve_safe_env_path(&family.worktree, relative_path)?;

    let keys_to_sync = match explicit_keys {
        Some(keys) => keys,
        None => {
            let report = scan_env_parity(repo_path)?;
            let wt_str = family.worktree.to_string_lossy();
            let wt = report
                .worktrees
                .iter()
                .find(|w| {
                    Path::new(&w.worktree_path) == family.worktree || w.worktree_path == wt_str
                })
                .ok_or_else(|| CommandError::plain("Worktree not found in parity scan"))?;
            let file = wt
                .files
                .iter()
                .find(|f| f.relative_path == relative_path)
                .ok_or_else(|| CommandError::plain("Target .env file not found in parity scan"))?;
            file.keys
                .iter()
                .filter(|k| k.status == ParityStatus::Missing)
                .map(|k| k.key.clone())
                .collect()
        }
    };

    let mut doc = read_and_parse_env_file(&target).map_err(CommandError::plain)?;
    let added_keys = doc.append_missing_keys(&keys_to_sync);
    if !added_keys.is_empty() {
        let serialized = doc.serialize();
        write_file_atomic_preserving_permissions(&target, &serialized)?;
    }

    Ok(EnvSyncResult {
        worktree_path: family.worktree.to_string_lossy().into_owned(),
        relative_path: relative_path.to_string(),
        added_keys,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn init_temp_git_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let status = Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .expect("git init");
        assert!(status.success());
        for args in [
            ["config", "user.email", "test@example.com"],
            ["config", "user.name", "Test User"],
        ] {
            assert!(Command::new("git")
                .args(args)
                .current_dir(root)
                .status()
                .expect("git config")
                .success());
        }
        fs::write(root.join("README.md"), "# Test\n").unwrap();
        assert!(Command::new("git")
            .args(["add", "README.md"])
            .current_dir(root)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .args(["commit", "-q", "-m", "init"])
            .current_dir(root)
            .status()
            .unwrap()
            .success());
        dir
    }

    #[test]
    fn parser_preserves_comments_blank_lines_export_and_quoting() {
        let input = "# Database config\n\nexport DB_URL=\"postgres://user:pass@localhost/db\" # primary\nAPI_KEY='secret-1'\nPLAIN=hello\nEMPTY=\n";
        let mut doc = DotenvDocument::parse(input);
        assert_eq!(doc.serialize(), input);
        assert_eq!(doc.malformed_lines(), vec![]);
        assert_eq!(
            doc.get_value("DB_URL"),
            Some((3, "postgres://user:pass@localhost/db"))
        );
        assert_eq!(doc.get_value("API_KEY"), Some((4, "secret-1")));
        assert_eq!(doc.get_value("PLAIN"), Some((5, "hello")));
        assert_eq!(doc.get_value("EMPTY"), Some((6, "")));

        assert!(doc.upsert_value("API_KEY", "rotated-key"));
        assert!(doc.upsert_value("PLAIN", "hello world # with comment"));
        let out = doc.serialize();
        assert!(out.starts_with(
            "# Database config\n\nexport DB_URL=\"postgres://user:pass@localhost/db\" # primary\n"
        ));
        assert!(out.contains("API_KEY='rotated-key'\n"));
        assert!(out.contains("PLAIN=\"hello world # with comment\"\n"));
        assert!(out.contains("EMPTY=\n"));
    }

    #[test]
    fn parser_reports_malformed_lines_without_leaking_raw_value() {
        let input = "GOOD=ok\nNOT_A_PAIR_SECRET_TOKEN_123\n=missing_key\nBROKEN=\"unterminated\n";
        let doc = DotenvDocument::parse(input);
        let malformed = doc.malformed_lines();
        assert_eq!(malformed.len(), 3);
        assert_eq!(malformed[0].0, 2);
        assert_eq!(malformed[1].0, 3);
        assert_eq!(malformed[2].0, 4);
        for (_, reason) in &malformed {
            assert!(!reason.contains("SECRET_TOKEN_123"));
            assert!(!reason.contains("unterminated"));
        }
    }

    #[test]
    fn append_missing_keys_preserves_existing_and_deduplicates() {
        let input = "# Top comment\nA=1\n";
        let mut doc = DotenvDocument::parse(input);
        let added = doc.append_missing_keys(&[
            "A".to_string(),
            "B".to_string(),
            "C".to_string(),
            "B".to_string(),
        ]);
        assert_eq!(added, vec!["B", "C"]);
        assert_eq!(doc.serialize(), "# Top comment\nA=1\nB=\nC=\n");
    }

    #[test]
    fn parity_diffing_classifies_matched_missing_extra_and_empty() {
        let template_doc = DotenvDocument::parse("A=1\nB=2\nC=3\n");
        let template_keys: Vec<String> = template_doc
            .summary_keys()
            .into_iter()
            .map(|(k, _, _)| k)
            .collect();
        let env_doc = DotenvDocument::parse("A=real\nB=\nEXTRA=val\n");
        let parity = build_file_parity(
            ".env",
            false,
            GitIgnoreStatus::Ignored,
            None,
            &env_doc,
            &template_keys,
        );
        assert_eq!(parity.matched_count, 1);
        assert_eq!(parity.empty_count, 1);
        assert_eq!(parity.missing_count, 1);
        assert_eq!(parity.extra_count, 1);
        assert!(!parity.unverified);

        let by_key: HashMap<_, _> = parity
            .keys
            .iter()
            .map(|k| (k.key.as_str(), (k.status, k.in_template)))
            .collect();
        assert_eq!(by_key["A"], (ParityStatus::Matched, true));
        assert_eq!(by_key["B"], (ParityStatus::Empty, true));
        assert_eq!(by_key["C"], (ParityStatus::Missing, true));
        assert_eq!(by_key["EXTRA"], (ParityStatus::Extra, false));
    }

    #[test]
    fn resolve_safe_env_path_rejects_traversal_and_non_dotenv() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".env"), "A=1\n").unwrap();
        fs::write(dir.path().join("README.md"), "hi\n").unwrap();

        assert!(resolve_safe_env_path(dir.path(), ".env").is_ok());
        assert!(resolve_safe_env_path(dir.path(), "../.env").is_err());
        assert!(resolve_safe_env_path(dir.path(), "/etc/passwd").is_err());
        assert!(resolve_safe_env_path(dir.path(), "README.md").is_err());
        assert!(resolve_safe_env_path(dir.path(), "").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn resolve_safe_env_path_rejects_symlinks() {
        use std::os::unix::fs::symlink;
        let outside = tempfile::tempdir().unwrap();
        let outside_env = outside.path().join(".env");
        fs::write(&outside_env, "SECRET=outside\n").unwrap();

        let repo = tempfile::tempdir().unwrap();
        let link_path = repo.path().join(".env.local");
        symlink(&outside_env, &link_path).unwrap();

        let err = resolve_safe_env_path(repo.path(), ".env.local").unwrap_err();
        assert!(
            err.message().to_lowercase().contains("symlink"),
            "unexpected error: {}",
            err.message()
        );
    }

    #[test]
    fn atomic_write_preserves_permissions_and_comments() {
        let dir = tempfile::tempdir().unwrap();
        let env_path = dir.path().join(".env");
        fs::write(&env_path, "# keep me\nKEY=old\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&env_path, fs::Permissions::from_mode(0o600)).unwrap();
        }

        let mut doc = DotenvDocument::parse(&fs::read_to_string(&env_path).unwrap());
        doc.upsert_value("KEY", "new_val");
        write_file_atomic_preserving_permissions(&env_path, &doc.serialize()).unwrap();

        assert_eq!(
            fs::read_to_string(&env_path).unwrap(),
            "# keep me\nKEY=new_val\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&env_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn scan_env_parity_never_serializes_plaintext_and_checks_gitignore() {
        let repo = init_temp_git_repo();
        let root = repo.path();
        let planted_secret = "sk_live_NEVER_LEAK_THIS_VALUE_987654321";

        fs::write(root.join(".gitignore"), ".env\n").unwrap();
        fs::write(root.join(".env.example"), "API_KEY=\nDB_HOST=\n").unwrap();
        fs::write(
            root.join(".env"),
            format!("API_KEY={planted_secret}\nEXTRA_KEY=extra_secret_42\n"),
        )
        .unwrap();
        fs::write(root.join(".env.local"), "API_KEY=unignored_secret\n").unwrap();
        fs::write(root.join(".env.tracked"), "API_KEY=tracked_secret\n").unwrap();

        assert!(Command::new("git")
            .args(["add", ".gitignore", ".env.example", ".env.tracked"])
            .current_dir(root)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .args(["commit", "-q", "-m", "add env files"])
            .current_dir(root)
            .status()
            .unwrap()
            .success());

        let report = scan_env_parity(&root.to_string_lossy()).expect("scan_env_parity");
        let serialized = serde_json::to_string(&report).expect("serialize report");

        assert!(
            !serialized.contains(planted_secret),
            "scan payload leaked plaintext secret!"
        );
        assert!(!serialized.contains("extra_secret_42"));
        assert!(!serialized.contains("unignored_secret"));
        assert!(!serialized.contains("tracked_secret"));

        assert_eq!(report.worktrees.len(), 1);
        let wt = &report.worktrees[0];
        assert_eq!(wt.template_file.as_deref(), Some(".env.example"));
        assert_eq!(wt.unignored_count, 1);
        assert_eq!(wt.tracked_count, 1);

        let by_name: HashMap<_, _> = wt
            .files
            .iter()
            .map(|f| (f.relative_path.as_str(), f))
            .collect();
        assert_eq!(by_name[".env"].gitignore_status, GitIgnoreStatus::Ignored);
        assert_eq!(by_name[".env"].missing_count, 1); // DB_HOST
        assert_eq!(by_name[".env"].extra_count, 1); // EXTRA_KEY
        assert_eq!(by_name[".env"].matched_count, 1); // API_KEY
        assert_eq!(
            by_name[".env.local"].gitignore_status,
            GitIgnoreStatus::Unignored
        );
        assert_eq!(
            by_name[".env.tracked"].gitignore_status,
            GitIgnoreStatus::Tracked
        );
        assert!(by_name[".env.example"].is_template);
    }

    #[test]
    fn template_filename_classification_matches_conventions() {
        assert!(is_template_filename(".env.example"));
        assert!(is_template_filename(".env.template"));
        assert!(is_template_filename(".env.sample"));
        assert!(is_template_filename(".env.dist"));
        assert!(is_template_filename(".env.local.example"));
        assert!(!is_template_filename(".env"));
        assert!(!is_template_filename(".env.local"));
        assert!(!is_template_filename(".env.production"));
    }
}
