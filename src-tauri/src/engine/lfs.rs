//! Git LFS lifecycle operations: version inspection, tracked patterns, tracked
//! files, locks, and streamed/cancellable pull, fetch, and prune.
//!
//! Every mutating command renders its exact argv once, validates its inputs
//! before touching git, acquires `repo_mutation_lock`, and passes that exact
//! argv to the policy gate (`judge`) before execution.

use crate::engine::git_cli::{git_text, git_text_with_timeout, validate_repo};
use crate::engine::git_writer::repo_mutation_lock;
use crate::engine::process::NETWORK_TIMEOUT;
use crate::engine::submodules::validate_submodule_path;
use crate::engine::task_runner::{run_git_streaming, RepoTaskProgressEvent};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

const LFS_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_LFS_FILES: usize = 2000;
const MAX_LFS_LOCKS: usize = 1000;

/// Result of probing `git lfs version`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LfsVersionInfo {
    pub installed: bool,
    pub version: Option<String>,
    pub raw: Option<String>,
    pub error: Option<String>,
}

/// One pattern tracked in `.gitattributes` by Git LFS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LfsTrackedPattern {
    pub pattern: String,
    pub source: String,
}

/// One file listed by `git lfs ls-files`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LfsFileEntry {
    pub oid: String,
    pub path: String,
    pub downloaded: bool,
    pub size_display: Option<String>,
}

/// One active LFS file lock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LfsLockInfo {
    pub id: String,
    pub path: String,
    pub owner: String,
    pub locked_at: Option<String>,
}

/// Combined read-only LFS snapshot for a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LfsStatusReport {
    pub version: LfsVersionInfo,
    pub patterns: Vec<LfsTrackedPattern>,
    pub files: Vec<LfsFileEntry>,
    pub files_truncated: bool,
}

/// Result of listing LFS locks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LfsLockList {
    pub locks: Vec<LfsLockInfo>,
    pub truncated: bool,
}

/// Validates an LFS track/untrack pattern so it can never be parsed as a flag
/// or carry control characters.
pub fn validate_lfs_pattern(pattern: &str) -> Result<String, CommandError> {
    let trimmed = pattern.trim();
    if trimmed.is_empty()
        || trimmed.len() > 256
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_control)
    {
        return Err("Enter a valid LFS file pattern (for example, *.psd)".into());
    }
    if trimmed.starts_with('-') {
        return Err("LFS pattern must not start with '-'".into());
    }
    Ok(trimmed.to_string())
}

/// Validates a repository-relative path for `git lfs lock` / `unlock`.
pub fn validate_lfs_path(path: &str) -> Result<String, CommandError> {
    let trimmed = path.trim();
    validate_submodule_path(trimmed)?;
    Ok(trimmed.to_string())
}

/// Parses `git lfs version` output such as
/// `git-lfs/3.5.1 (GitHub; darwin arm64; go 1.22.0)` into `git-lfs/3.5.1`.
pub fn parse_lfs_version(raw: &str) -> Option<String> {
    let first = raw.trim().split_whitespace().next()?;
    if first.is_empty() {
        return None;
    }
    Some(first.to_string())
}

/// Parses `git lfs track` listing output:
/// ```text
/// Listing tracked patterns
///     *.psd (.gitattributes)
///     assets/*.glb (.gitattributes)
/// Listing excluded patterns
/// ```
pub fn parse_tracked_patterns(raw: &str) -> Vec<LfsTrackedPattern> {
    let mut out = Vec::new();
    let mut in_tracked = true;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.eq_ignore_ascii_case("Listing tracked patterns") {
            in_tracked = true;
            continue;
        }
        if trimmed.eq_ignore_ascii_case("Listing excluded patterns") {
            in_tracked = false;
            continue;
        }
        if !in_tracked {
            continue;
        }
        if let Some((pattern, rest)) = trimmed.rsplit_once(" (") {
            if let Some(source) = rest.strip_suffix(')') {
                let p = pattern.trim();
                if !p.is_empty() {
                    out.push(LfsTrackedPattern {
                        pattern: p.to_string(),
                        source: source.trim().to_string(),
                    });
                }
            }
        }
    }
    out
}

/// Parses `git lfs ls-files --long --size` output:
/// `<oid> * <path> (<size>)` (downloaded) or `<oid> - <path> (<size>)` (pointer).
pub fn parse_ls_files(raw: &str) -> (Vec<LfsFileEntry>, bool) {
    let mut files = Vec::new();
    let mut truncated = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if files.len() >= MAX_LFS_FILES {
            truncated = true;
            break;
        }
        let Some((oid, after_oid)) = trimmed.split_once(' ') else {
            continue;
        };
        let rest = after_oid.trim_start();
        let (downloaded, path_and_size) = if let Some(after) = rest.strip_prefix("* ") {
            (true, after.trim())
        } else if let Some(after) = rest.strip_prefix("- ") {
            (false, after.trim())
        } else {
            continue;
        };
        let (path, size_display) = match path_and_size.strip_suffix(')').and_then(|head| {
            head.rfind(" (")
                .map(|idx| (head[..idx].trim(), Some(head[idx + 2..].trim().to_string())))
        }) {
            Some((p, size)) => (p, size),
            None => (path_and_size, None),
        };
        if path.is_empty() {
            continue;
        }
        files.push(LfsFileEntry {
            oid: oid.to_string(),
            path: path.to_string(),
            downloaded,
            size_display,
        });
    }
    (files, truncated)
}

#[derive(Deserialize)]
struct RawLfsLockOwner {
    name: Option<String>,
}

#[derive(Deserialize)]
struct RawLfsLock {
    id: Option<String>,
    path: String,
    owner: Option<RawLfsLockOwner>,
    locked_at: Option<String>,
}

/// Parses `git lfs locks --json` output, falling back to plain text lines if
/// an older git-lfs returned tabular output.
pub fn parse_locks_output(raw: &str) -> LfsLockList {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return LfsLockList {
            locks: Vec::new(),
            truncated: false,
        };
    }
    if let Ok(parsed) = serde_json::from_str::<Vec<RawLfsLock>>(trimmed) {
        let truncated = parsed.len() > MAX_LFS_LOCKS;
        let locks = parsed
            .into_iter()
            .take(MAX_LFS_LOCKS)
            .map(|item| LfsLockInfo {
                id: item.id.unwrap_or_default(),
                path: item.path,
                owner: item
                    .owner
                    .and_then(|o| o.name)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "unknown".to_string()),
                locked_at: item.locked_at,
            })
            .collect();
        return LfsLockList { locks, truncated };
    }

    // Fallback tabular parser: `<path>\t<owner>\tID:<id>`
    let mut locks = Vec::new();
    let mut truncated = false;
    for line in trimmed.lines() {
        if locks.len() >= MAX_LFS_LOCKS {
            truncated = true;
            break;
        }
        let cols: Vec<&str> = line
            .split('\t')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if cols.len() >= 2 {
            let id = cols
                .get(2)
                .map(|s| s.strip_prefix("ID:").unwrap_or(s).to_string())
                .unwrap_or_default();
            locks.push(LfsLockInfo {
                id,
                path: cols[0].to_string(),
                owner: cols[1].to_string(),
                locked_at: None,
            });
        }
    }
    LfsLockList { locks, truncated }
}

/// Builds the exact argv for `git lfs track <pattern>`.
pub fn track_argv(pattern: &str) -> Vec<String> {
    vec![
        "git".into(),
        "lfs".into(),
        "track".into(),
        "--".into(),
        pattern.into(),
    ]
}

/// Builds the exact argv for `git lfs untrack <pattern>`.
pub fn untrack_argv(pattern: &str) -> Vec<String> {
    vec![
        "git".into(),
        "lfs".into(),
        "untrack".into(),
        "--".into(),
        pattern.into(),
    ]
}

/// Builds the exact argv for `git lfs pull`.
pub fn pull_argv() -> Vec<String> {
    vec!["git".into(), "lfs".into(), "pull".into()]
}

/// Builds the exact argv for `git lfs fetch [--all] [--recent]`.
pub fn fetch_argv(all: bool, recent: bool) -> Vec<String> {
    let mut argv = vec!["git".into(), "lfs".into(), "fetch".into()];
    if all {
        argv.push("--all".into());
    }
    if recent {
        argv.push("--recent".into());
    }
    argv
}

/// Builds the exact argv for `git lfs prune [--dry-run]`.
pub fn prune_argv(dry_run: bool) -> Vec<String> {
    let mut argv = vec!["git".into(), "lfs".into(), "prune".into()];
    if dry_run {
        argv.push("--dry-run".into());
    }
    argv
}

/// Builds the exact argv for `git lfs lock -- <path>`.
pub fn lock_argv(path: &str) -> Vec<String> {
    vec![
        "git".into(),
        "lfs".into(),
        "lock".into(),
        "--".into(),
        path.into(),
    ]
}

/// Builds the exact argv for `git lfs unlock [--force] -- <path>`.
pub fn unlock_argv(path: &str, force: bool) -> Vec<String> {
    let mut argv = vec!["git".into(), "lfs".into(), "unlock".into()];
    if force {
        argv.push("--force".into());
    }
    argv.push("--".into());
    argv.push(path.into());
    argv
}

/// Probes whether `git-lfs` is installed and returns its version.
pub fn version_in(repo: &Path) -> LfsVersionInfo {
    match git_text_with_timeout(repo, &["lfs", "version"], LFS_PROBE_TIMEOUT) {
        Ok(raw) => {
            let trimmed = raw.trim().to_string();
            LfsVersionInfo {
                installed: true,
                version: parse_lfs_version(&trimmed),
                raw: Some(trimmed),
                error: None,
            }
        }
        Err(err) => LfsVersionInfo {
            installed: false,
            version: None,
            raw: None,
            error: Some(err.into_message()),
        },
    }
}

pub fn version(repo_path: &str) -> Result<LfsVersionInfo, CommandError> {
    let repo = validate_repo(repo_path)?;
    Ok(version_in(&repo))
}

/// Reads LFS version, tracked patterns, and tracked files for `repo_path`.
pub fn status(repo_path: &str) -> Result<LfsStatusReport, CommandError> {
    let repo = validate_repo(repo_path)?;
    let ver = version_in(&repo);
    if !ver.installed {
        return Ok(LfsStatusReport {
            version: ver,
            patterns: Vec::new(),
            files: Vec::new(),
            files_truncated: false,
        });
    }
    let track_raw = git_text(&repo, &["lfs", "track"]).unwrap_or_default();
    let patterns = parse_tracked_patterns(&track_raw);
    let ls_raw = git_text(&repo, &["lfs", "ls-files", "--long", "--size"]).unwrap_or_default();
    let (files, files_truncated) = parse_ls_files(&ls_raw);
    Ok(LfsStatusReport {
        version: ver,
        patterns,
        files,
        files_truncated,
    })
}

/// Lists active LFS locks for `repo_path`.
pub fn locks(repo_path: &str) -> Result<LfsLockList, CommandError> {
    let repo = validate_repo(repo_path)?;
    let raw = git_text_with_timeout(&repo, &["lfs", "locks", "--json"], Duration::from_secs(15))?;
    Ok(parse_locks_output(&raw))
}

/// Runs a non-streaming mutating LFS command under `repo_mutation_lock` after
/// judging its exact argv.
pub fn run_mutating_with<J, V>(
    repo_path: &str,
    argv: &[String],
    judge: J,
) -> Result<(V, String), CommandError>
where
    J: FnOnce(&[&str]) -> Result<V, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    let lock = repo_mutation_lock(&repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let verdict = judge(&refs)?;
    let output = git_text(repo.as_path(), &refs[1..])?;
    Ok((verdict, output))
}

/// Runs a streaming mutating LFS command (`pull`, `fetch`, `prune`) under
/// `repo_mutation_lock` after judging its exact argv, emitting structured
/// progress events and supporting cooperative cancellation.
pub fn run_streaming_with<J, V>(
    repo_path: &str,
    argv: &[String],
    kind: &str,
    operation_id: Option<&str>,
    judge: J,
    on_progress: &mut dyn FnMut(&RepoTaskProgressEvent),
) -> Result<(V, String), CommandError>
where
    J: FnOnce(&[&str]) -> Result<V, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    let lock = repo_mutation_lock(&repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let verdict = judge(&refs)?;
    let output = run_git_streaming(
        repo.as_path(),
        &refs[1..],
        kind,
        operation_id,
        Some(NETWORK_TIMEOUT),
        on_progress,
    )?;
    Ok((verdict, output))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lfs_version_string() {
        assert_eq!(
            parse_lfs_version("git-lfs/3.5.1 (GitHub; darwin arm64; go 1.22.0)"),
            Some("git-lfs/3.5.1".to_string())
        );
        assert_eq!(parse_lfs_version("   "), None);
    }

    #[test]
    fn parses_tracked_patterns_and_ignores_excluded() {
        let raw = "\
Listing tracked patterns
    *.psd (.gitattributes)
    assets/*.glb (.gitattributes)
Listing excluded patterns
    *.txt (.gitattributes)
";
        let patterns = parse_tracked_patterns(raw);
        assert_eq!(
            patterns,
            vec![
                LfsTrackedPattern {
                    pattern: "*.psd".into(),
                    source: ".gitattributes".into(),
                },
                LfsTrackedPattern {
                    pattern: "assets/*.glb".into(),
                    source: ".gitattributes".into(),
                },
            ]
        );
    }

    #[test]
    fn parses_ls_files_long_size() {
        let raw = "\
a1b2c3d4 * assets/hero_rig.glb (14 MB)
e5f6a7b8 - audio/ambient_loop.wav (42 MB)
";
        let (files, truncated) = parse_ls_files(raw);
        assert!(!truncated);
        assert_eq!(files.len(), 2);
        assert!(files[0].downloaded);
        assert_eq!(files[0].path, "assets/hero_rig.glb");
        assert_eq!(files[0].size_display.as_deref(), Some("14 MB"));
        assert!(!files[1].downloaded);
        assert_eq!(files[1].path, "audio/ambient_loop.wav");
    }

    #[test]
    fn parses_locks_json_and_tabular_fallback() {
        let json = r#"[{"id":"42","path":"assets/hero_rig.glb","owner":{"name":"m.chen"},"locked_at":"2026-01-01T00:00:00Z"}]"#;
        let list = parse_locks_output(json);
        assert!(!list.truncated);
        assert_eq!(list.locks.len(), 1);
        assert_eq!(list.locks[0].id, "42");
        assert_eq!(list.locks[0].path, "assets/hero_rig.glb");
        assert_eq!(list.locks[0].owner, "m.chen");

        let tabular = "ui/splash_master.psd\te.vance\tID:99\n";
        let list2 = parse_locks_output(tabular);
        assert_eq!(list2.locks.len(), 1);
        assert_eq!(list2.locks[0].id, "99");
        assert_eq!(list2.locks[0].owner, "e.vance");
    }

    #[test]
    fn validates_patterns_and_builds_lockstep_argv() {
        assert!(validate_lfs_pattern("--evil").is_err());
        assert!(validate_lfs_pattern("").is_err());
        assert!(validate_lfs_pattern("*.psd").is_ok());

        assert_eq!(
            track_argv("*.psd"),
            vec!["git", "lfs", "track", "--", "*.psd"]
        );
        assert_eq!(
            untrack_argv("*.psd"),
            vec!["git", "lfs", "untrack", "--", "*.psd"]
        );
        assert_eq!(pull_argv(), vec!["git", "lfs", "pull"]);
        assert_eq!(
            fetch_argv(true, true),
            vec!["git", "lfs", "fetch", "--all", "--recent"]
        );
        assert_eq!(prune_argv(true), vec!["git", "lfs", "prune", "--dry-run"]);
        assert_eq!(
            lock_argv("assets/hero.glb"),
            vec!["git", "lfs", "lock", "--", "assets/hero.glb"]
        );
        assert_eq!(
            unlock_argv("assets/hero.glb", true),
            vec!["git", "lfs", "unlock", "--force", "--", "assets/hero.glb"]
        );
    }
}
