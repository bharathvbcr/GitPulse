//! Read-only, bounded local Git repository discovery for the welcome hub.
//!
//! # Security and privacy invariants
//!
//! - **Zero automatic startup scans:** This module runs only when explicitly
//!   invoked by a user action (either scanning a user-picked folder or an
//!   explicit opt-in scan of standard non-TCC developer roots).
//! - **Zero macOS TCC touches in standard-root mode:** Standard-root discovery
//!   only probes `~/code`, `~/dev`, `~/projects`, `~/src`, `~/workspace`, and
//!   `~/repos` directly by path without enumerating `$HOME` or touching
//!   `~/Desktop`, `~/Documents`, `~/Downloads`, or `~/.Trash`.
//! - **Zero Git subprocess execution:** Repository detection inspects only
//!   filesystem markers (`.git` directories or regular `.git` gitfiles) and
//!   computes trust scope via [`crate::repository_trust::inspect`], which never
//!   spawns `git` or executes hooks, filters, or repository config.
//! - **Strict scan bounds:** Enforces maximum depth (3), maximum discovered
//!   repositories (200), maximum visited directory entries (10,000), symlink
//!   cycle protection, and skips `.git`, `node_modules`, `target`, `.venv`, and
//!   hidden dot-directories.

use crate::ipc_error::{CommandError, IpcError};
use crate::repository_trust::TrustScope;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Maximum directory traversal depth below each scan root (root is depth 0).
pub const MAX_SCAN_DEPTH: usize = 3;
/// Maximum number of discovered repositories returned in one scan.
pub const MAX_DISCOVERED_REPOS: usize = 200;
/// Maximum number of directory entries visited across all roots in one scan.
pub const MAX_VISITED_ENTRIES: usize = 10_000;
/// Maximum bytes read when checking whether a regular `.git` file is a gitfile.
const MAX_GITFILE_BYTES: u64 = 4096;

/// Standard non-TCC developer folders probed only on explicit opt-in.
pub const STANDARD_DEV_ROOTS: &[&str] = &["code", "dev", "projects", "src", "workspace", "repos"];

/// macOS TCC-protected folders that standard-root discovery must never enter.
const TCC_PROTECTED_SUBDIRS: &[&str] = &["Desktop", "Documents", "Downloads", ".Trash"];

/// Directory names always skipped during discovery.
const SKIP_DIR_NAMES: &[&str] = &[".git", "node_modules", "target", ".venv"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredLocalRepo {
    /// Canonical filesystem path of the repository working tree.
    pub path: String,
    /// Human-readable display name (final path component).
    pub name: String,
    /// Canonical parent folder path (used to group repos and inspect folder trust).
    pub parent_folder: String,
    /// Current trust scope (`none`, `inert`, `checkout`, `repository`, or `folder`).
    pub trust_scope: TrustScope,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalRepoDiscoveryResult {
    /// Canonical root directories that were scanned.
    pub scanned_roots: Vec<String>,
    /// Discovered Git repositories, deduplicated and sorted deterministically.
    pub repositories: Vec<DiscoveredLocalRepo>,
    /// True if any scan bound (depth, max repos, or max visited entries) triggered.
    pub truncated: bool,
    /// True if `MAX_SCAN_DEPTH` prevented descending into deeper subdirectories.
    pub depth_truncated: bool,
    /// True if `MAX_DISCOVERED_REPOS` was reached.
    pub repo_limit_reached: bool,
    /// True if `MAX_VISITED_ENTRIES` was reached.
    pub entry_limit_reached: bool,
    /// Total number of directory entries visited during the scan.
    pub visited_entries: usize,
    /// Non-fatal warnings encountered during scanning.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct ScanLimits {
    pub max_depth: usize,
    pub max_repos: usize,
    pub max_entries: usize,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_depth: MAX_SCAN_DEPTH,
            max_repos: MAX_DISCOVERED_REPOS,
            max_entries: MAX_VISITED_ENTRIES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum VisitedDirKey {
    #[cfg(unix)]
    DevIno(u64, u64),
    Path(PathBuf),
}

impl VisitedDirKey {
    fn for_canonical(canonical: &Path) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if let Ok(meta) = fs::metadata(canonical) {
                return Self::DevIno(meta.dev(), meta.ino());
            }
        }
        Self::Path(canonical.to_path_buf())
    }
}

/// Read-only local repository discovery IPC command.
///
/// Runs on a blocking worker thread via `tokio::task::spawn_blocking`.
/// Scans either a user-picked `root_path` or, when `scan_standard_roots` is
/// explicitly `Some(true)`, standard non-TCC developer roots under `$HOME`.
#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_discover_local_repos(
    root_path: Option<String>,
    scan_standard_roots: Option<bool>,
) -> Result<LocalRepoDiscoveryResult, IpcError> {
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_discover_local_repos"), move || {
            discover_local_repos(root_path.as_deref(), scan_standard_roots.unwrap_or(false))
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("local repository discovery task failed: {e}")))?
}

/// Synchronous entry point for discovering local Git repositories.
pub fn discover_local_repos(
    root_path: Option<&str>,
    scan_standard_roots: bool,
) -> Result<LocalRepoDiscoveryResult, CommandError> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    discover_local_repos_with_limits(
        root_path.map(Path::new),
        scan_standard_roots,
        home.as_deref(),
        ScanLimits::default(),
    )
}

pub fn discover_local_repos_with_limits(
    root_path: Option<&Path>,
    scan_standard_roots: bool,
    home: Option<&Path>,
    limits: ScanLimits,
) -> Result<LocalRepoDiscoveryResult, CommandError> {
    let mut result = LocalRepoDiscoveryResult::default();
    let mut roots_to_scan: Vec<PathBuf> = Vec::new();

    if let Some(raw_root) = root_path.filter(|p| !p.as_os_str().is_empty()) {
        let canonical = fs::canonicalize(raw_root).map_err(|err| {
            CommandError::plain(format!(
                "Cannot access folder '{}': {err}",
                raw_root.display()
            ))
        })?;
        if !canonical.is_dir() {
            return Err(CommandError::plain(format!(
                "'{}' is not a directory",
                canonical.display()
            )));
        }
        roots_to_scan.push(canonical);
    } else if scan_standard_roots {
        let Some(home_dir) = home else {
            result
                .warnings
                .push("Home directory is unavailable; skipping standard folder scan.".to_owned());
            return Ok(result);
        };
        let canonical_home = fs::canonicalize(home_dir).unwrap_or_else(|_| home_dir.to_path_buf());
        let excluded_tcc: Vec<PathBuf> = TCC_PROTECTED_SUBDIRS
            .iter()
            .map(|sub| {
                let raw = canonical_home.join(sub);
                fs::canonicalize(&raw).unwrap_or(raw)
            })
            .collect();

        for name in STANDARD_DEV_ROOTS {
            let candidate = canonical_home.join(name);
            // Probe only the named developer subdirectory; never enumerate $HOME.
            let Ok(_) = fs::symlink_metadata(&candidate) else {
                continue;
            };
            let Ok(canonical) = fs::canonicalize(&candidate) else {
                continue;
            };
            if !canonical.is_dir() {
                continue;
            }
            if excluded_tcc.iter().any(|tcc| canonical.starts_with(tcc)) {
                result.warnings.push(format!(
                    "Skipped '{}' because it resolves into a protected folder.",
                    candidate.display()
                ));
                continue;
            }
            roots_to_scan.push(canonical);
        }
    } else {
        // Explicit opt-in only: never scan anything when neither mode is requested.
        return Ok(result);
    }

    let mut visited_dirs: HashSet<VisitedDirKey> = HashSet::new();
    let mut seen_repo_paths: BTreeSet<String> = BTreeSet::new();

    for root in roots_to_scan {
        let root_str = root.to_string_lossy().into_owned();
        if !result.scanned_roots.contains(&root_str) {
            result.scanned_roots.push(root_str);
        }
        scan_dir(
            &root,
            0,
            limits,
            &mut visited_dirs,
            &mut seen_repo_paths,
            &mut result,
        );
        if result.repo_limit_reached || result.entry_limit_reached {
            break;
        }
    }

    result.repositories.sort_by(|a, b| {
        a.parent_folder
            .cmp(&b.parent_folder)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.path.cmp(&b.path))
    });
    result.truncated =
        result.depth_truncated || result.repo_limit_reached || result.entry_limit_reached;

    Ok(result)
}

fn scan_dir(
    canonical_dir: &Path,
    depth: usize,
    limits: ScanLimits,
    visited_dirs: &mut HashSet<VisitedDirKey>,
    seen_repo_paths: &mut BTreeSet<String>,
    result: &mut LocalRepoDiscoveryResult,
) {
    if result.repo_limit_reached || result.entry_limit_reached {
        return;
    }

    let key = VisitedDirKey::for_canonical(canonical_dir);
    if !visited_dirs.insert(key) {
        return;
    }

    if is_git_repo_dir(canonical_dir) {
        if result.repositories.len() >= limits.max_repos {
            result.repo_limit_reached = true;
            return;
        }
        let path_str = canonical_dir.to_string_lossy().into_owned();
        if seen_repo_paths.insert(path_str.clone()) {
            let name = canonical_dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| path_str.clone());
            let parent_folder = canonical_dir
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| path_str.clone());
            // `repository_trust::inspect` never spawns git; it reads only metadata & config text.
            let trust_scope = crate::repository_trust::inspect(&path_str)
                .map(|preview| preview.scope)
                .unwrap_or(TrustScope::None);
            result.repositories.push(DiscoveredLocalRepo {
                path: path_str,
                name,
                parent_folder,
                trust_scope,
            });
        }
        // Stop descending once a Git repository root is identified.
        return;
    }

    let entries = match fs::read_dir(canonical_dir) {
        Ok(entries) => entries,
        Err(err) => {
            result.warnings.push(format!(
                "Could not read '{}': {err}",
                canonical_dir.display()
            ));
            return;
        }
    };

    let mut child_dirs: Vec<PathBuf> = Vec::new();
    for entry_res in entries {
        if result.visited_entries >= limits.max_entries {
            result.entry_limit_reached = true;
            return;
        }
        result.visited_entries += 1;

        let Ok(entry) = entry_res else {
            continue;
        };
        let file_name = entry.file_name();
        let name_lossy = file_name.to_string_lossy();
        if should_skip_dir_name(&name_lossy) {
            continue;
        }

        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() && !file_type.is_symlink() {
            continue;
        }

        let child_path = entry.path();
        let Ok(canonical_child) = fs::canonicalize(&child_path) else {
            continue;
        };
        if !canonical_child.is_dir() {
            continue;
        }

        if depth >= limits.max_depth {
            result.depth_truncated = true;
            continue;
        }

        child_dirs.push(canonical_child);
    }

    child_dirs.sort();
    for child in child_dirs {
        if result.repo_limit_reached || result.entry_limit_reached {
            break;
        }
        scan_dir(
            &child,
            depth + 1,
            limits,
            visited_dirs,
            seen_repo_paths,
            result,
        );
    }
}

fn should_skip_dir_name(name: &str) -> bool {
    name.starts_with('.') || SKIP_DIR_NAMES.contains(&name)
}

/// Detects a Git repository purely via filesystem markers:
/// a `.git` directory or a regular `.git` gitfile starting with `gitdir:`.
/// Never spawns `git` or executes hooks, filters, or repository config.
fn is_git_repo_dir(dir: &Path) -> bool {
    let dot_git = dir.join(".git");
    let Ok(meta) = fs::symlink_metadata(&dot_git) else {
        return false;
    };
    if meta.is_dir() {
        return true;
    }
    if meta.is_file() {
        let Ok(file) = fs::File::open(&dot_git) else {
            return false;
        };
        let mut buf = String::new();
        if file
            .take(MAX_GITFILE_BYTES)
            .read_to_string(&mut buf)
            .is_ok()
        {
            return buf.trim_start().starts_with("gitdir:");
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_git_dir_repo(path: &Path) {
        fs::create_dir_all(path.join(".git")).expect("create .git dir");
    }

    fn make_gitfile_repo(path: &Path, target_gitdir: &Path) {
        fs::create_dir_all(path).expect("create repo dir");
        fs::write(
            path.join(".git"),
            format!("gitdir: {}\n", target_gitdir.display()),
        )
        .expect("write .git gitfile");
    }

    #[test]
    fn discovers_git_dir_and_gitfile_repos_within_depth_limit() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path();

        // Depth 1: .git directory
        let repo_a = root.join("repo-a");
        make_git_dir_repo(&repo_a);

        // Depth 2: .git gitfile (worktree/submodule style)
        let external_gitdir = root.join(".hidden-gitdir");
        fs::create_dir_all(&external_gitdir).expect("create hidden gitdir");
        let repo_b = root.join("org").join("repo-b");
        make_gitfile_repo(&repo_b, &external_gitdir);

        // Depth 3: allowed
        let repo_c = root.join("org").join("team").join("repo-c");
        make_git_dir_repo(&repo_c);

        // Depth 4: exceeds MAX_SCAN_DEPTH (3)
        let repo_d = root.join("org").join("team").join("deep").join("repo-d");
        make_git_dir_repo(&repo_d);

        // Regular non-gitfile .git file should not be detected
        let fake_repo = root.join("not-a-repo");
        fs::create_dir_all(&fake_repo).expect("create fake dir");
        fs::write(fake_repo.join(".git"), "not a gitdir pointer\n").expect("write fake .git");

        let res = discover_local_repos_with_limits(Some(root), false, None, ScanLimits::default())
            .expect("discovery should succeed");

        let names: Vec<&str> = res.repositories.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["repo-a", "repo-b", "repo-c"]);
        assert!(
            res.depth_truncated,
            "depth 4 dir should set depth_truncated"
        );
        assert!(res.truncated);
        assert!(!res.repo_limit_reached);
        assert!(!res.entry_limit_reached);
    }

    #[test]
    fn skips_excluded_and_hidden_directories() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path();

        make_git_dir_repo(&root.join("good-repo"));
        make_git_dir_repo(&root.join("node_modules").join("dep-repo"));
        make_git_dir_repo(&root.join("target").join("build-repo"));
        make_git_dir_repo(&root.join(".venv").join("venv-repo"));
        make_git_dir_repo(&root.join(".hidden-dir").join("secret-repo"));

        let res = discover_local_repos_with_limits(Some(root), false, None, ScanLimits::default())
            .expect("discovery should succeed");

        let names: Vec<&str> = res.repositories.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["good-repo"]);
    }

    #[test]
    fn enforces_repo_cap_and_entry_cap() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path();

        for i in 0..6 {
            make_git_dir_repo(&root.join(format!("repo-{i:02}")));
        }

        // Test repo cap
        let repo_capped = discover_local_repos_with_limits(
            Some(root),
            false,
            None,
            ScanLimits {
                max_depth: MAX_SCAN_DEPTH,
                max_repos: 3,
                max_entries: MAX_VISITED_ENTRIES,
            },
        )
        .expect("repo cap scan");
        assert_eq!(repo_capped.repositories.len(), 3);
        assert!(repo_capped.repo_limit_reached);
        assert!(repo_capped.truncated);

        // Test entry cap
        let entry_capped = discover_local_repos_with_limits(
            Some(root),
            false,
            None,
            ScanLimits {
                max_depth: MAX_SCAN_DEPTH,
                max_repos: MAX_DISCOVERED_REPOS,
                max_entries: 2,
            },
        )
        .expect("entry cap scan");
        assert!(entry_capped.entry_limit_reached);
        assert!(entry_capped.truncated);
        assert!(entry_capped.visited_entries <= 2);
    }

    #[cfg(unix)]
    #[test]
    fn handles_symlink_loops_without_hanging() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path();
        let dir_a = root.join("a");
        fs::create_dir_all(&dir_a).expect("create a");
        make_git_dir_repo(&dir_a.join("real-repo"));
        symlink(&dir_a, dir_a.join("loop-back")).expect("create symlink loop");
        symlink(root, dir_a.join("loop-root")).expect("create root symlink loop");

        let res = discover_local_repos_with_limits(Some(root), false, None, ScanLimits::default())
            .expect("symlink loop scan should succeed");

        let names: Vec<&str> = res.repositories.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["real-repo"]);
    }

    #[test]
    fn standard_roots_exclude_tcc_paths_and_require_opt_in() {
        let tmp = TempDir::new().expect("tempdir");
        let fake_home = tmp.path();

        // Standard non-TCC developer folders
        make_git_dir_repo(&fake_home.join("code").join("alpha"));
        make_git_dir_repo(&fake_home.join("dev").join("beta"));
        // TCC-protected folders that must NEVER be scanned
        make_git_dir_repo(&fake_home.join("Desktop").join("desktop-repo"));
        make_git_dir_repo(&fake_home.join("Documents").join("docs-repo"));
        make_git_dir_repo(&fake_home.join("Downloads").join("dl-repo"));
        make_git_dir_repo(&fake_home.join(".Trash").join("trash-repo"));

        // Neither root_path nor scan_standard_roots -> scans nothing
        let empty =
            discover_local_repos_with_limits(None, false, Some(fake_home), ScanLimits::default())
                .expect("opt-out scan");
        assert!(empty.repositories.is_empty());
        assert!(empty.scanned_roots.is_empty());

        // Explicit opt-in standard roots scan -> only code/ and dev/, never Desktop/Documents/Downloads/.Trash
        let opt_in =
            discover_local_repos_with_limits(None, true, Some(fake_home), ScanLimits::default())
                .expect("opt-in standard root scan");
        let names: Vec<&str> = opt_in
            .repositories
            .iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(names, vec!["alpha", "beta"]);
        for root in &opt_in.scanned_roots {
            assert!(!root.contains("Desktop"));
            assert!(!root.contains("Documents"));
            assert!(!root.contains("Downloads"));
            assert!(!root.contains(".Trash"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn standard_roots_skip_symlink_into_tcc_folder() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().expect("tempdir");
        let fake_home = tmp.path();
        let docs_code = fake_home.join("Documents").join("hidden-code");
        make_git_dir_repo(&docs_code.join("secret"));
        symlink(&docs_code, fake_home.join("code")).expect("symlink code -> Documents");

        let res =
            discover_local_repos_with_limits(None, true, Some(fake_home), ScanLimits::default())
                .expect("tcc symlink scan");
        assert!(res.repositories.is_empty());
        assert!(!res.warnings.is_empty());
    }
}
