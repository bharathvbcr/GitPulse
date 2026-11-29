//! Step 3 Option A: Container Git Boundary.
//!
//! Containerized agents NEVER receive a read-write bind mount of the host repository's
//! `<git-common-dir>` (which houses shared `hooks/`, `config`, `objects/`, and `refs/`).
//! Instead:
//! 1. Host creates a 1-commit shallow standalone local clone inside a lane directory
//!    outside `$TMPDIR` (`default_container_lane_root`) via `prepare_isolated_shallow_clone`.
//! 2. Container works strictly inside `/workspace` on its own isolated `.git` directory.
//! 3. Host fetches the lane branch back from the isolated clone into a Waylode lane branch
//!    (`fetch_lane_back_to_host`) with `-c core.hooksPath=/dev/null` and
//!    `GIT_CONFIG_NOSYSTEM=1` (preserving `clone_dir` if fetch fails so work is never lost).

use crate::engine::git_cli;
use crate::engine::process::{BoundedRun, DEFAULT_TIMEOUT, NETWORK_TIMEOUT};
use crate::ipc_error::CommandError;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsolatedGitLane {
    pub host_repo_root: PathBuf,
    pub clone_dir: PathBuf,
    pub lane_branch: String,
    pub base_commit: String,
}

/// Returns a container lane directory outside `$TMPDIR` (`/private/var/folders`) so
/// container workspace clones do not sit inside sandboxed temp paths.
pub fn default_container_lane_root(lane_id: &str) -> PathBuf {
    let clean: String = lane_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    let leaf = if clean.is_empty() {
        "default".to_owned()
    } else {
        clean
    };
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home)
            .join(".waylode")
            .join("container-lanes")
            .join(leaf);
    }
    PathBuf::from("/tmp/waylode-container-lanes").join(leaf)
}

/// Validates container bind mounts, explicitly refusing any RW bind mount that
/// overlaps, equals, or contains `<git-common-dir>` or `.git/hooks` / `.git/config`.
pub fn validate_container_mounts(
    mounts: &[String],
    git_common_dir: Option<&Path>,
) -> Result<(), String> {
    let common_norm = git_common_dir.map(|p| {
        p.canonicalize()
            .unwrap_or_else(|_| p.to_path_buf())
            .to_string_lossy()
            .into_owned()
    });

    for spec in mounts {
        let (src, is_ro) = parse_bind_mount_source_and_ro(spec);
        if is_ro {
            continue;
        }
        let src_norm = Path::new(&src)
            .canonicalize()
            .unwrap_or_else(|_| PathBuf::from(&src))
            .to_string_lossy()
            .into_owned();

        let src_lower = src_norm.to_ascii_lowercase();
        if src_lower.ends_with("/.git")
            || src_lower.contains("/.git/hooks")
            || src_lower.contains("/.git/config")
        {
            return Err(format!(
                "Refusing RW container bind mount touching git admin path: {spec}"
            ));
        }

        if let Some(common) = &common_norm {
            if src_norm == *common
                || path_is_ancestor(Path::new(&src_norm), Path::new(common))
                || path_is_ancestor(Path::new(common), Path::new(&src_norm))
            {
                return Err(format!(
                    "Refusing RW container bind mount of <git-common-dir> ('{common}'): {spec}"
                ));
            }
        }
    }
    Ok(())
}

fn path_is_ancestor(parent: &Path, child: &Path) -> bool {
    child.starts_with(parent)
}

fn parse_bind_mount_source_and_ro(spec: &str) -> (String, bool) {
    if spec.contains("source=") || spec.contains("src=") {
        let mut src = String::new();
        let mut ro = false;
        for part in spec.split(',') {
            let trimmed = part.trim();
            if trimmed.eq_ignore_ascii_case("readonly") || trimmed.eq_ignore_ascii_case("ro") {
                ro = true;
            } else if let Some((k, v)) = trimmed.split_once('=') {
                let k_low = k.trim().to_ascii_lowercase();
                let v_low = v.trim().to_ascii_lowercase();
                if k_low == "source" || k_low == "src" {
                    src = v.trim().to_owned();
                } else if (k_low == "readonly" || k_low == "ro") && v_low == "true" {
                    ro = true;
                }
            }
        }
        return (src, ro);
    }

    let parts: Vec<&str> = spec.split(':').collect();
    let src = parts.first().copied().unwrap_or_default().trim().to_owned();
    let ro = parts
        .get(2)
        .is_some_and(|opts| opts.split(',').any(|o| o.trim().eq_ignore_ascii_case("ro")));
    (src, ro)
}

/// Strictly validates lane branch names so refspec metacharacters and protected trunk
/// branches (`main`, `master`, `HEAD`) can never be targeted.
pub fn is_safe_lane_branch(name: &str) -> bool {
    if name.is_empty()
        || name.len() > 128
        || name.starts_with('-')
        || name.starts_with('/')
        || name.ends_with('/')
        || name.ends_with('.')
        || name.ends_with(".lock")
        || name.contains("..")
        || name.contains("//")
        || name.contains("@{")
        || name.contains('\0')
        || name.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '*' | ':' | '?' | '[' | '\\' | '~' | '^')
        })
    {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    !matches!(lower.as_str(), "main" | "master" | "head")
}

/// Environment every boundary git command runs with, on top of what the git seam
/// pins (`GIT_TERMINAL_PROMPT=0` among it): no system-wide config is read.
const BOUNDARY_ENV: &[(&str, &str)] = &[("GIT_CONFIG_NOSYSTEM", "1")];

/// One finished boundary git command as text, or why it is not an answer: a
/// spawn the seam refused, output cut at a cap, a cancel, or a non-zero exit.
/// `failed` words the non-zero exit from git's stderr.
fn finished(
    run: Result<BoundedRun, CommandError>,
    what: &str,
    failed: impl FnOnce(&str) -> String,
) -> Result<String, String> {
    let run = run.map_err(|e| format!("failed to run {what}: {}", e.message()))?;
    if run.cancelled {
        return Err(format!("{what} was cancelled"));
    }
    let run = run
        .require_complete(what)
        .map_err(|e| e.message().to_owned())?;
    if !run.success {
        return Err(failed(String::from_utf8_lossy(&run.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&run.stdout).into_owned())
}

/// A path git is handed as an argument: absolute, because the repository-less
/// seam runs git from a neutral directory, and UTF-8, because the seam takes
/// `&str` arguments.
fn path_arg(path: &Path) -> Result<String, String> {
    let absolute =
        std::path::absolute(path).map_err(|e| format!("cannot resolve {}: {e}", path.display()))?;
    absolute
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("path is not valid UTF-8: {}", absolute.display()))
}

/// Git inside an isolated clone, through the repository-less seam with
/// `-C <clone>`. The clone is container-written and never joins the trust
/// store, so it is not run as a trusted repository: hooks are pointed at
/// `/dev/null`, system config is skipped, and the seam's pinned config
/// (`core.fsmonitor=false` among it) still applies.
fn git_in_clone(
    clone_dir: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<BoundedRun, CommandError> {
    let clone = path_arg(clone_dir)?;
    let mut argv = vec!["-c", "core.hooksPath=/dev/null", "-C", clone.as_str()];
    argv.extend_from_slice(args);
    git_cli::git_global_observed_with_env(&argv, timeout, &mut (), BOUNDARY_ENV)
}

/// Creates a 1-commit shallow standalone clone of `host_repo_root` inside `clone_dir`
/// for Option A container isolation (never sharing host `<git-common-dir>`).
pub fn prepare_isolated_shallow_clone(
    host_repo_root: &Path,
    clone_dir: &Path,
    lane_branch: &str,
) -> Result<IsolatedGitLane, String> {
    // Validate branch BEFORE touching the filesystem.
    if !is_safe_lane_branch(lane_branch) {
        return Err(format!("invalid lane branch name: '{lane_branch}'"));
    }
    if clone_dir.exists() {
        return Err(format!(
            "isolated clone destination already exists: {}",
            clone_dir.display()
        ));
    }

    let host_canon = host_repo_root
        .canonicalize()
        .map_err(|e| format!("failed to canonicalize host repo: {e}"))?;

    let base_commit = finished(
        git_cli::git_captured_with_env(
            &host_canon,
            &["rev-parse", "HEAD"],
            DEFAULT_TIMEOUT,
            BOUNDARY_ENV,
        ),
        "git rev-parse HEAD",
        |err| format!("git rev-parse HEAD failed: {err}"),
    )?
    .trim()
    .to_owned();

    let file_url = format!("file://{}", host_canon.display());
    let clone_arg = path_arg(clone_dir)?;
    finished(
        git_cli::git_global_observed_with_env(
            &[
                "clone",
                "--depth",
                "1",
                "--no-hardlinks",
                &file_url,
                &clone_arg,
            ],
            NETWORK_TIMEOUT,
            &mut (),
            BOUNDARY_ENV,
        ),
        "git clone --depth 1",
        |err| format!("isolated shallow clone failed: {err}"),
    )?;

    if !clone_dir.join(".git").is_dir() {
        return Err("isolated clone did not produce a standalone .git directory".into());
    }

    // Honor resolved `base_commit` explicitly when creating the lane branch.
    finished(
        git_in_clone(
            clone_dir,
            &["checkout", "-B", lane_branch, &base_commit],
            NETWORK_TIMEOUT,
        ),
        "git checkout -B",
        |err| format!("failed to create lane branch '{lane_branch}': {err}"),
    )?;

    Ok(IsolatedGitLane {
        host_repo_root: host_canon,
        clone_dir: clone_dir.to_path_buf(),
        lane_branch: lane_branch.to_owned(),
        base_commit,
    })
}

/// Host-side fetch of `lane.lane_branch` from the container's isolated clone back to
/// `refs/heads/<lane_branch>` on the host repository.
///
/// Runs with `-c core.hooksPath=/dev/null` and `GIT_CONFIG_NOSYSTEM=1` so no hook
/// can execute during fetch, and NEVER deletes `lane.clone_dir` on failure.
pub fn fetch_lane_back_to_host(lane: &IsolatedGitLane) -> Result<String, String> {
    if !is_safe_lane_branch(&lane.lane_branch) {
        return Err(format!("invalid lane branch name: '{}'", lane.lane_branch));
    }
    let refspec = format!(
        "+refs/heads/{}:refs/heads/{}",
        lane.lane_branch, lane.lane_branch
    );
    let clone_arg = path_arg(&lane.clone_dir)?;
    finished(
        git_cli::git_captured_with_env(
            &lane.host_repo_root,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "fetch",
                "--no-tags",
                &clone_arg,
                &refspec,
            ],
            NETWORK_TIMEOUT,
            BOUNDARY_ENV,
        ),
        "host git fetch",
        |err| {
            format!(
                "host git fetch failed (preserving {}): {err}",
                lane.clone_dir.display()
            )
        },
    )?;

    let lane_ref = format!("refs/heads/{}", lane.lane_branch);
    let sha = finished(
        git_cli::git_captured_with_env(
            &lane.host_repo_root,
            &["rev-parse", &lane_ref],
            DEFAULT_TIMEOUT,
            BOUNDARY_ENV,
        ),
        "git rev-parse lane branch",
        |_| "failed to resolve fetched lane branch SHA".to_owned(),
    )?;
    Ok(sha.trim().to_owned())
}

/// Report produced by [`verify_lane_clone_clean`] before deleting a container lane checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneCleanReport {
    pub clean: bool,
    pub dirty_entries: Vec<String>,
    pub stash_entries: Vec<String>,
    pub extra_branches: Vec<String>,
}

/// Verifies that an isolated container clone has NO uncommitted/untracked files,
/// NO stashes, and NO unmerged commits on local branches other than `lane_branch`
/// before `lane_root` may be deleted.
pub fn verify_lane_clone_clean(
    clone_dir: &Path,
    lane_branch: &str,
) -> Result<CloneCleanReport, String> {
    if !is_safe_lane_branch(lane_branch) {
        return Err(format!("invalid lane branch name: '{lane_branch}'"));
    }

    let git_ro = |args: &[&str]| -> Result<String, String> {
        let what = format!("git {args:?}");
        finished(
            git_in_clone(clone_dir, args, DEFAULT_TIMEOUT),
            &what,
            |err| format!("{what} failed: {err}"),
        )
    };

    let status_out = git_ro(&["status", "--porcelain"])?;
    let dirty_entries: Vec<String> = status_out
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect();

    let stash_out = git_ro(&["stash", "list"])?;
    let stash_entries: Vec<String> = stash_out
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect();

    let branches_out = git_ro(&["for-each-ref", "--format=%(refname:short)", "refs/heads"])?;
    let mut extra_branches = Vec::new();
    let target_ref = format!("refs/heads/{lane_branch}");
    for branch in branches_out
        .lines()
        .map(str::trim)
        .filter(|b| !b.is_empty())
    {
        if branch == lane_branch {
            continue;
        }
        let other_ref = format!("refs/heads/{branch}");
        let range = format!("{target_ref}..{other_ref}");
        match git_ro(&["rev-list", "--count", &range]) {
            Ok(count_str) => {
                let count = count_str.trim().parse::<u64>().unwrap_or(1);
                if count > 0 {
                    extra_branches.push(format!("{branch} ({count} unmerged commits)"));
                }
            }
            Err(_) => {
                extra_branches.push(branch.to_owned());
            }
        }
    }

    let clean = dirty_entries.is_empty() && stash_entries.is_empty() && extra_branches.is_empty();
    Ok(CloneCleanReport {
        clean,
        dirty_entries,
        stash_entries,
        extra_branches,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::git_in;

    #[test]
    fn refuses_rw_bind_mount_of_git_common_dir() {
        let common = Path::new("/tmp/main-repo/.git");
        let mounts = vec![
            "/tmp/workspace:/workspace:rw".to_owned(),
            "/tmp/main-repo/.git:/workspace/.git".to_owned(),
        ];
        let err = validate_container_mounts(&mounts, Some(common)).unwrap_err();
        assert!(err.contains("git-common-dir") || err.contains("git admin"));

        let ro_mounts = vec![
            "/tmp/isolated-lane:/workspace:rw".to_owned(),
            "/tmp/other:/readonly:ro".to_owned(),
        ];
        assert!(validate_container_mounts(&ro_mounts, Some(common)).is_ok());
    }

    #[test]
    fn rejects_unsafe_lane_branch_names_and_protected_trunks() {
        for bad in [
            "",
            "main",
            "master",
            "HEAD",
            "-upload-pack=evil",
            "lane..escape",
            "lane:refs/heads/main",
            "lane*",
            "lane?",
            "lane[0]",
            "lane.lock",
        ] {
            assert!(!is_safe_lane_branch(bad), "{bad:?} must be rejected");
        }
        assert!(is_safe_lane_branch("waylode-lane/term-1"));
    }

    #[test]
    fn default_container_lane_root_avoids_var_folders_tmpdir() {
        let p = default_container_lane_root("term-123");
        let s = p.to_string_lossy();
        assert!(!s.contains("/var/folders/"));
        assert!(s.ends_with("term-123"));
    }

    #[test]
    fn option_a_shallow_clone_and_host_fetch_roundtrip_preserves_clone_on_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let host_repo = tmp.path().join("host-repo");
        std::fs::create_dir_all(&host_repo).unwrap();

        git_in(&host_repo, &["init"]);
        std::fs::write(host_repo.join("README.md"), "base\n").unwrap();
        git_in(&host_repo, &["add", "README.md"]);
        git_in(&host_repo, &["commit", "-m", "initial"]);

        let clone_dir = tmp.path().join("lane-clone");
        let lane = prepare_isolated_shallow_clone(&host_repo, &clone_dir, "lane/test-1").unwrap();
        assert!(clone_dir.join(".git").is_dir());

        std::fs::write(clone_dir.join("work.txt"), "isolated work\n").unwrap();
        git_in(&clone_dir, &["add", "work.txt"]);
        git_in(&clone_dir, &["commit", "-m", "lane work"]);

        let fetched_sha = fetch_lane_back_to_host(&lane).unwrap();
        assert!(!fetched_sha.is_empty());
        assert_ne!(fetched_sha, lane.base_commit);

        // If fetch fails (e.g. missing target branch), clone_dir MUST still exist on disk.
        let mut missing_branch = lane.clone();
        missing_branch.lane_branch = "lane/does-not-exist".into();
        assert!(fetch_lane_back_to_host(&missing_branch).is_err());
        assert!(clone_dir.exists());
    }

    #[test]
    fn verify_lane_clone_clean_detects_dirty_files_stashes_and_unmerged_extra_branches() {
        let tmp = tempfile::tempdir().unwrap();
        let host_repo = tmp.path().join("host-repo");
        std::fs::create_dir_all(&host_repo).unwrap();

        git_in(&host_repo, &["init"]);
        std::fs::write(host_repo.join("README.md"), "base\n").unwrap();
        git_in(&host_repo, &["add", "README.md"]);
        git_in(&host_repo, &["commit", "-m", "initial"]);

        let clone_dir = tmp.path().join("lane-clone");
        let lane = prepare_isolated_shallow_clone(&host_repo, &clone_dir, "lane/clean-1").unwrap();
        assert!(
            verify_lane_clone_clean(&clone_dir, &lane.lane_branch)
                .unwrap()
                .clean
        );

        // 1. Untracked file -> unclean.
        std::fs::write(clone_dir.join("untracked.txt"), "wip\n").unwrap();
        let rep_dirty = verify_lane_clone_clean(&clone_dir, &lane.lane_branch).unwrap();
        assert!(!rep_dirty.clean);
        assert!(!rep_dirty.dirty_entries.is_empty());
        std::fs::remove_file(clone_dir.join("untracked.txt")).unwrap();

        // 2. Stashed change -> unclean.
        std::fs::write(clone_dir.join("README.md"), "stashed\n").unwrap();
        git_in(&clone_dir, &["stash", "push", "-m", "wip-stash"]);
        let rep_stash = verify_lane_clone_clean(&clone_dir, &lane.lane_branch).unwrap();
        assert!(!rep_stash.clean);
        assert!(!rep_stash.stash_entries.is_empty());
        git_in(&clone_dir, &["stash", "drop"]);

        // 3. Extra local branch with unmerged commit -> unclean.
        git_in(&clone_dir, &["checkout", "-b", "lane/extra-side"]);
        std::fs::write(clone_dir.join("side.txt"), "side\n").unwrap();
        git_in(&clone_dir, &["add", "side.txt"]);
        git_in(&clone_dir, &["commit", "-m", "side commit"]);
        git_in(&clone_dir, &["checkout", &lane.lane_branch]);
        let rep_branch = verify_lane_clone_clean(&clone_dir, &lane.lane_branch).unwrap();
        assert!(!rep_branch.clean);
        assert!(!rep_branch.extra_branches.is_empty());
    }
}
