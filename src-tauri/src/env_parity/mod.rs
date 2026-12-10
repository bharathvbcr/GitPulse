//! Worktree `.env` parity engine and on-demand secret-safe editing.
//!
//! Scans `.env*` files across the main checkout and linked worktrees using
//! `crate::engine::worktree::list_worktrees_scanned`, verifies `.gitignore`
//! coverage with `git check-ignore`, and computes missing/extra key drift
//! against `.env.example` (or fallback templates) without ever returning
//! plaintext values in scan payloads.

pub mod gitignore;
pub mod io;
pub mod parser;

use crate::engine::worktree::{
    list_worktrees_scanned, resolve_worktree_family, resolve_worktree_family_git_safe, ScanDepth,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Priority order when selecting a baseline template `.env` file.
const TEMPLATE_PRIORITY: &[&str] = &[".env.example", ".env.sample", ".env.template", ".env.dist"];

/// Metadata for a single key in a `.env` file. Never carries the plaintext value.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnvKeyEntry {
    pub key: String,
    /// 1-based line number in the file.
    pub line: usize,
    pub is_empty: bool,
    /// `"matched"` or `"extra"` relative to the parity baseline.
    pub status: String,
}

/// Parity and `.gitignore` summary for one `.env*` file in a worktree.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnvFileParity {
    pub worktree_path: String,
    pub worktree_name: String,
    pub is_main: bool,
    pub relative_path: String,
    pub is_template: bool,
    /// `"ignored"` | `"unignored"` | `"tracked"` | `"unknown"`.
    pub gitignore_status: String,
    pub key_count: usize,
    pub missing_keys: Vec<String>,
    pub extra_keys: Vec<String>,
    pub entries: Vec<EnvKeyEntry>,
}

/// Full repository + worktree `.env` parity report.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnvParityReport {
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    /// Human-readable description of the baseline used for key comparison
    /// (e.g. `".env.example"`), or `None` when no baseline exists.
    #[serde(default)]
    pub baseline_source: Option<String>,
    pub baseline_key_count: usize,
    /// Non-template `.env*` files that are tracked or not ignored by Git.
    pub unignored_count: usize,
    /// Non-template `.env*` files with at least one missing key.
    pub drift_file_count: usize,
    pub files: Vec<EnvFileParity>,
    pub scanned_at_ms: u64,
}

/// On-demand revealed value for a single key in a single `.env` file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnvRevealedValue {
    pub key: String,
    pub value: String,
    pub line: Option<usize>,
    pub is_empty: bool,
}

/// Result of an atomic `.env` mutation (`cmd_update_env_entry` or `cmd_sync_missing_env_keys`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnvMutationResult {
    pub updated_keys: Vec<String>,
    pub file: EnvFileParity,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Lists non-symlink `.env*` regular files directly in `worktree_root`.
fn discover_env_files(worktree_root: &Path) -> Vec<String> {
    let Ok(read_dir) = fs::read_dir(worktree_root) else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    for entry in read_dir.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        // Refuse symlinks and directories.
        if file_type.is_symlink() || !file_type.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(String::from) else {
            continue;
        };
        if io::is_env_filename(&name) {
            names.push(name);
        }
    }
    names.sort();
    names
}

struct DiscoveredWorktreeFile {
    worktree_path: String,
    worktree_name: String,
    is_main: bool,
    relative_path: String,
    is_template: bool,
    gitignore_status: gitignore::GitignoreStatus,
    parsed: Vec<parser::ParsedEnvEntry>,
}

/// Scans `.env*` files across the main checkout and all linked worktrees.
pub fn scan_env_parity(repo_path: &str) -> Result<EnvParityReport, CommandError> {
    let worktrees = list_worktrees_scanned(repo_path, ScanDepth::Listing)?;
    let scanned_at_ms = now_ms();

    let mut discovered: Vec<DiscoveredWorktreeFile> = Vec::new();

    for wt in &worktrees {
        if wt.is_bare || wt.is_prunable {
            continue;
        }
        let wt_root = PathBuf::from(&wt.path);
        if !wt_root.is_dir() {
            continue;
        }
        let env_names = discover_env_files(&wt_root);
        if env_names.is_empty() {
            continue;
        }
        let statuses = gitignore::check_gitignore_statuses(&wt_root, &env_names);
        for name in env_names {
            let content = match io::read_env_file_safe(&wt_root, &name) {
                Ok(text) => text,
                Err(_) => continue,
            };
            let parsed = parser::parse_dotenv(&content);
            let gitignore_status = statuses
                .get(&name)
                .copied()
                .unwrap_or(gitignore::GitignoreStatus::Unknown);
            discovered.push(DiscoveredWorktreeFile {
                worktree_path: wt.path.clone(),
                worktree_name: wt.name.clone(),
                is_main: wt.is_main,
                relative_path: name.clone(),
                is_template: io::is_template_env_filename(&name),
                gitignore_status,
                parsed,
            });
        }
    }

    // Determine baseline keys: prefer main worktree's template in TEMPLATE_PRIORITY order,
    // then any worktree's template, then main worktree's `.env`.
    let (baseline_source, baseline_keys) = select_baseline(&discovered);
    let baseline_set: HashSet<&str> = baseline_keys.iter().map(String::as_str).collect();

    let mut files: Vec<EnvFileParity> = Vec::with_capacity(discovered.len());
    let mut unignored_count = 0usize;
    let mut drift_file_count = 0usize;

    for item in discovered {
        let parity = build_file_parity(item, &baseline_keys, &baseline_set);
        if !parity.is_template
            && matches!(parity.gitignore_status.as_str(), "unignored" | "tracked")
        {
            unignored_count += 1;
        }
        if !parity.is_template && !parity.missing_keys.is_empty() {
            drift_file_count += 1;
        }
        files.push(parity);
    }

    // Sort: non-template files with unignored/missing issues first, main before linked, then path.
    files.sort_by(|a, b| {
        a.is_template
            .cmp(&b.is_template)
            .then_with(|| b.is_main.cmp(&a.is_main))
            .then_with(|| a.worktree_name.cmp(&b.worktree_name))
            .then_with(|| a.relative_path.cmp(&b.relative_path))
    });

    Ok(EnvParityReport {
        ok: true,
        error: None,
        baseline_source,
        baseline_key_count: baseline_keys.len(),
        unignored_count,
        drift_file_count,
        files,
        scanned_at_ms,
    })
}

fn select_baseline(files: &[DiscoveredWorktreeFile]) -> (Option<String>, Vec<String>) {
    // 1. Main worktree template in priority order
    for candidate in TEMPLATE_PRIORITY {
        if let Some(found) = files
            .iter()
            .find(|f| f.is_main && f.relative_path == *candidate)
        {
            return (
                Some(found.relative_path.clone()),
                found.parsed.iter().map(|e| e.key.clone()).collect(),
            );
        }
    }
    // 2. Any worktree template in priority order
    for candidate in TEMPLATE_PRIORITY {
        if let Some(found) = files.iter().find(|f| f.relative_path == *candidate) {
            return (
                Some(format!("{}/{}", found.worktree_name, found.relative_path)),
                found.parsed.iter().map(|e| e.key.clone()).collect(),
            );
        }
    }
    // 3. Fallback: main worktree `.env`
    if let Some(found) = files
        .iter()
        .find(|f| f.is_main && f.relative_path == ".env")
    {
        return (
            Some("main .env".to_string()),
            found.parsed.iter().map(|e| e.key.clone()).collect(),
        );
    }
    (None, Vec::new())
}

fn build_file_parity(
    item: DiscoveredWorktreeFile,
    baseline_keys: &[String],
    baseline_set: &HashSet<&str>,
) -> EnvFileParity {
    let present_keys: HashSet<&str> = item.parsed.iter().map(|e| e.key.as_str()).collect();

    let missing_keys: Vec<String> = if item.is_template || baseline_keys.is_empty() {
        Vec::new()
    } else {
        baseline_keys
            .iter()
            .filter(|k| !present_keys.contains(k.as_str()))
            .cloned()
            .collect()
    };

    let mut extra_keys: Vec<String> = Vec::new();
    let entries: Vec<EnvKeyEntry> = item
        .parsed
        .iter()
        .map(|entry| {
            let is_extra = !item.is_template
                && !baseline_set.is_empty()
                && !baseline_set.contains(entry.key.as_str());
            if is_extra {
                extra_keys.push(entry.key.clone());
            }
            EnvKeyEntry {
                key: entry.key.clone(),
                line: entry.line,
                is_empty: entry.is_empty,
                status: if is_extra {
                    "extra".to_string()
                } else {
                    "matched".to_string()
                },
            }
        })
        .collect();

    EnvFileParity {
        worktree_path: item.worktree_path,
        worktree_name: item.worktree_name,
        is_main: item.is_main,
        relative_path: item.relative_path,
        is_template: item.is_template,
        gitignore_status: item.gitignore_status.as_str().to_string(),
        key_count: entries.len(),
        missing_keys,
        extra_keys,
        entries,
    }
}

/// Reveals a single key's plaintext value on demand for an authenticated worktree.
pub fn reveal_env_value(
    repo_path: &str,
    worktree_path: &str,
    relative_path: &str,
    key: &str,
) -> Result<EnvRevealedValue, CommandError> {
    if !parser::is_valid_env_key(key) {
        return Err(format!("Invalid environment key name `{key}`.").into());
    }
    let family = resolve_worktree_family_git_safe(repo_path, worktree_path)?;
    reveal_env_value_in_worktree(&family.worktree, relative_path, key)
}

pub(crate) fn reveal_env_value_in_worktree(
    worktree_root: &Path,
    relative_path: &str,
    key: &str,
) -> Result<EnvRevealedValue, CommandError> {
    if !parser::is_valid_env_key(key) {
        return Err(format!("Invalid environment key name `{key}`.").into());
    }
    let content = io::read_env_file_safe(worktree_root, relative_path)?;
    let parsed = parser::parse_dotenv(&content);
    if let Some(entry) = parsed.into_iter().find(|e| e.key == key) {
        Ok(EnvRevealedValue {
            key: entry.key,
            is_empty: entry.is_empty,
            value: entry.value,
            line: Some(entry.line),
        })
    } else {
        Ok(EnvRevealedValue {
            key: key.to_string(),
            value: String::new(),
            line: None,
            is_empty: true,
        })
    }
}

/// Updates (or adds) a single key in a `.env*` file atomically, preserving comments
/// and formatting, then returns the refreshed parity metadata for that file.
pub fn update_env_entry(
    repo_path: &str,
    worktree_path: &str,
    relative_path: &str,
    key: &str,
    value: &str,
) -> Result<EnvMutationResult, CommandError> {
    if !parser::is_valid_env_key(key) {
        return Err(format!("Invalid environment key name `{key}`.").into());
    }
    let family = resolve_worktree_family(repo_path, worktree_path)?;
    let existing = io::read_env_file_safe(&family.worktree, relative_path)?;
    let updated = parser::update_key_in_content(&existing, key, value);
    io::write_env_file_atomic(&family.worktree, relative_path, &updated)?;

    let report = scan_env_parity(repo_path)?;
    let file = find_file_in_report(&report, &family.worktree, worktree_path, relative_path)?;
    Ok(EnvMutationResult {
        updated_keys: vec![key.to_string()],
        file,
    })
}

/// Appends missing keys as empty placeholders (`KEY=`) atomically, preserving
/// comments and formatting, then returns the refreshed parity metadata.
pub fn sync_missing_env_keys(
    repo_path: &str,
    worktree_path: &str,
    relative_path: &str,
    keys: &[String],
) -> Result<EnvMutationResult, CommandError> {
    if keys.is_empty() {
        return Err("No keys were provided to add.".into());
    }
    for key in keys {
        if !parser::is_valid_env_key(key) {
            return Err(format!("Invalid environment key name `{key}`.").into());
        }
    }
    let family = resolve_worktree_family(repo_path, worktree_path)?;
    let existing = io::read_env_file_safe(&family.worktree, relative_path)?;
    let (updated, added) = parser::append_missing_keys(&existing, keys);
    if !added.is_empty() {
        io::write_env_file_atomic(&family.worktree, relative_path, &updated)?;
    }

    let report = scan_env_parity(repo_path)?;
    let file = find_file_in_report(&report, &family.worktree, worktree_path, relative_path)?;
    Ok(EnvMutationResult {
        updated_keys: added,
        file,
    })
}

fn find_file_in_report(
    report: &EnvParityReport,
    canonical_worktree: &Path,
    raw_worktree_path: &str,
    relative_path: &str,
) -> Result<EnvFileParity, CommandError> {
    let canonical_str = canonical_worktree.to_string_lossy();
    let canonical_map: HashMap<&str, &EnvFileParity> = report
        .files
        .iter()
        .filter(|f| f.relative_path == relative_path)
        .map(|f| (f.worktree_path.as_str(), f))
        .collect();

    if let Some(found) = canonical_map
        .get(raw_worktree_path)
        .or_else(|| canonical_map.get(canonical_str.as_ref()))
    {
        return Ok((*found).clone());
    }

    // Fallback: canonicalize each candidate path to handle macOS /private/var symlinks.
    for file in &report.files {
        if file.relative_path != relative_path {
            continue;
        }
        if let Ok(canon) = fs::canonicalize(&file.worktree_path) {
            if canon == canonical_worktree {
                return Ok(file.clone());
            }
        }
    }

    Err(format!("Updated `{relative_path}` could not be located in parity scan.").into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::process::Command;

    #[test]
    fn parser_preserves_comments_blank_lines_and_export_prefixes() {
        let input = "# Database settings\nexport DB_HOST=localhost\n\nAPI_KEY=\"secret value\"\n# trailing comment\nEMPTY_VAR=\n";
        let parsed = parser::parse_dotenv(input);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].key, "DB_HOST");
        assert_eq!(parsed[0].value, "localhost");
        assert_eq!(parsed[0].line, 2);
        assert!(!parsed[0].is_empty);

        assert_eq!(parsed[1].key, "API_KEY");
        assert_eq!(parsed[1].value, "secret value");
        assert_eq!(parsed[1].line, 4);

        assert_eq!(parsed[2].key, "EMPTY_VAR");
        assert_eq!(parsed[2].value, "");
        assert!(parsed[2].is_empty);

        let updated = parser::update_key_in_content(input, "DB_HOST", "db.internal");
        assert_eq!(
            updated,
            "# Database settings\nexport DB_HOST=db.internal\n\nAPI_KEY=\"secret value\"\n# trailing comment\nEMPTY_VAR=\n"
        );

        let updated_quoted = parser::update_key_in_content(&updated, "API_KEY", "new value #1");
        assert!(updated_quoted.contains("API_KEY=\"new value #1\""));
        assert!(updated_quoted.contains("# Database settings"));
        assert!(updated_quoted.contains("# trailing comment"));
    }

    #[test]
    fn parser_appends_missing_keys_without_disturbing_existing_content() {
        let input = "# Header\nFOO=bar\n";
        let (out, added) = parser::append_missing_keys(
            input,
            &["FOO".to_string(), "BAZ".to_string(), "QUX".to_string()],
        );
        assert_eq!(added, vec!["BAZ".to_string(), "QUX".to_string()]);
        assert_eq!(out, "# Header\nFOO=bar\nBAZ=\nQUX=\n");
    }

    #[test]
    fn parser_rejects_invalid_keys() {
        assert!(!parser::is_valid_env_key(""));
        assert!(!parser::is_valid_env_key("1ABC"));
        assert!(!parser::is_valid_env_key("FOO=BAR"));
        assert!(!parser::is_valid_env_key("FOO\nBAR"));
        assert!(parser::is_valid_env_key("DATABASE_URL_2"));
    }

    #[test]
    fn containment_refuses_traversal_and_non_env_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join(".env"), "A=1\n").unwrap();
        fs::write(root.join("README.md"), "hello").unwrap();

        assert!(io::resolve_contained_env_path(root, "../.env").is_err());
        assert!(io::resolve_contained_env_path(root, "/etc/passwd").is_err());
        assert!(io::resolve_contained_env_path(root, "README.md").is_err());
        assert!(io::resolve_contained_env_path(root, ".env").is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn containment_and_io_refuse_symlinks() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, "SECRET=topsecret\n").unwrap();
        symlink(&outside, root.join(".env")).unwrap();

        assert!(io::resolve_contained_env_path(root, ".env").is_err());
        assert!(io::read_env_file_safe(root, ".env").is_err());
        assert!(io::write_env_file_atomic(root, ".env", "SECRET=overwritten\n").is_err());
        // Original outside file must remain untouched.
        assert_eq!(fs::read_to_string(&outside).unwrap(), "SECRET=topsecret\n");
    }

    #[test]
    fn atomic_write_preserves_comments_and_updates_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let original = "# keep me\nFOO=old\nBAR=stay\n";
        fs::write(root.join(".env"), original).unwrap();

        let next = parser::update_key_in_content(original, "FOO", "new value");
        io::write_env_file_atomic(root, ".env", &next).unwrap();

        let on_disk = fs::read_to_string(root.join(".env")).unwrap();
        assert_eq!(on_disk, "# keep me\nFOO=\"new value\"\nBAR=stay\n");

        let revealed = reveal_env_value_in_worktree(root, ".env", "FOO").unwrap();
        assert_eq!(revealed.value, "new value");
        assert_eq!(revealed.line, Some(2));
        assert!(!revealed.is_empty);
    }

    #[test]
    fn gitignore_verifier_distinguishes_tracked_ignored_and_unignored() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        assert!(Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status_locked()
            .unwrap()
            .success());

        fs::write(root.join(".gitignore"), ".env.local\n").unwrap();
        fs::write(root.join(".env.example"), "A=\nB=\n").unwrap();
        fs::write(root.join(".env.local"), "A=1\n").unwrap();
        fs::write(root.join(".env"), "A=1\n").unwrap();

        assert!(Command::new("git")
            .args(["add", ".gitignore", ".env.example"])
            .current_dir(root)
            .status_locked()
            .unwrap()
            .success());

        let statuses = gitignore::check_gitignore_statuses(
            root,
            &[
                ".env.example".to_string(),
                ".env.local".to_string(),
                ".env".to_string(),
            ],
        );

        assert_eq!(
            statuses.get(".env.example"),
            Some(&gitignore::GitignoreStatus::Tracked)
        );
        assert_eq!(
            statuses.get(".env.local"),
            Some(&gitignore::GitignoreStatus::Ignored)
        );
        assert_eq!(
            statuses.get(".env"),
            Some(&gitignore::GitignoreStatus::Unignored)
        );
    }

    #[test]
    fn parity_diff_computes_missing_and_extra_keys_without_values() {
        let discovered = vec![
            DiscoveredWorktreeFile {
                worktree_path: "/repo".to_string(),
                worktree_name: "repo".to_string(),
                is_main: true,
                relative_path: ".env.example".to_string(),
                is_template: true,
                gitignore_status: gitignore::GitignoreStatus::Tracked,
                parsed: parser::parse_dotenv("DB_URL=\nAPI_KEY=\nPORT=3000\n"),
            },
            DiscoveredWorktreeFile {
                worktree_path: "/repo-wt".to_string(),
                worktree_name: "repo-wt".to_string(),
                is_main: false,
                relative_path: ".env".to_string(),
                is_template: false,
                gitignore_status: gitignore::GitignoreStatus::Ignored,
                parsed: parser::parse_dotenv("DB_URL=postgres://secret\nEXTRA_FLAG=true\n"),
            },
        ];

        let (source, baseline) = select_baseline(&discovered);
        assert_eq!(source.as_deref(), Some(".env.example"));
        assert_eq!(baseline, vec!["DB_URL", "API_KEY", "PORT"]);

        let baseline_set: HashSet<&str> = baseline.iter().map(String::as_str).collect();
        let wt_parity = build_file_parity(
            DiscoveredWorktreeFile {
                worktree_path: "/repo-wt".to_string(),
                worktree_name: "repo-wt".to_string(),
                is_main: false,
                relative_path: ".env".to_string(),
                is_template: false,
                gitignore_status: gitignore::GitignoreStatus::Ignored,
                parsed: parser::parse_dotenv("DB_URL=postgres://secret\nEXTRA_FLAG=true\n"),
            },
            &baseline,
            &baseline_set,
        );

        assert_eq!(wt_parity.missing_keys, vec!["API_KEY", "PORT"]);
        assert_eq!(wt_parity.extra_keys, vec!["EXTRA_FLAG"]);
        let serialized = serde_json::to_string(&wt_parity).unwrap();
        assert!(!serialized.contains("postgres://secret"));
    }
}
