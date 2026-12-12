//! `.gitignore` and Git index tracking verification for `.env*` files.

use crate::procguard::LockedSpawn;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Command;

/// Git tracking and ignore state for one `.env*` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitignoreStatus {
    Ignored,
    Unignored,
    Tracked,
    Unknown,
}

impl GitignoreStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ignored => "ignored",
            Self::Unignored => "unignored",
            Self::Tracked => "tracked",
            Self::Unknown => "unknown",
        }
    }
}

/// Checks tracking and `.gitignore` status for a batch of repo-relative paths
/// inside `worktree_root`.
///
/// Runs at most two `git` invocations per worktree:
/// 1. `git ls-files -z -- <paths>` to identify tracked files.
/// 2. `git check-ignore --no-index -- <paths>` to identify ignored files.
///
/// `git check-ignore` exits with code 1 when none of the paths are ignored,
/// which is treated as a normal empty result rather than an error.
pub fn check_gitignore_statuses(
    worktree_root: &Path,
    relative_paths: &[String],
) -> HashMap<String, GitignoreStatus> {
    let mut result: HashMap<String, GitignoreStatus> = HashMap::new();
    if relative_paths.is_empty() {
        return result;
    }

    let tracked = match git_ls_files(worktree_root, relative_paths) {
        Ok(set) => set,
        Err(_) => {
            for p in relative_paths {
                result.insert(p.clone(), GitignoreStatus::Unknown);
            }
            return result;
        }
    };

    let untracked_paths: Vec<&str> = relative_paths
        .iter()
        .filter(|p| !tracked.contains(p.as_str()))
        .map(String::as_str)
        .collect();

    let ignored = if untracked_paths.is_empty() {
        Ok(HashSet::new())
    } else {
        git_check_ignore(worktree_root, &untracked_paths)
    };

    for path in relative_paths {
        if tracked.contains(path) {
            result.insert(path.clone(), GitignoreStatus::Tracked);
        } else {
            match &ignored {
                Ok(set) if set.contains(path) => {
                    result.insert(path.clone(), GitignoreStatus::Ignored);
                }
                Ok(_) => {
                    result.insert(path.clone(), GitignoreStatus::Unignored);
                }
                Err(_) => {
                    result.insert(path.clone(), GitignoreStatus::Unknown);
                }
            }
        }
    }

    result
}

fn git_ls_files(worktree_root: &Path, paths: &[String]) -> Result<HashSet<String>, ()> {
    let output = Command::new("git")
        .arg("-C")
        .arg(worktree_root)
        .args(["ls-files", "-z", "--"])
        .args(paths)
        .output_locked()
        .map_err(|_| ())?;

    if !output.status.success() {
        return Err(());
    }

    Ok(parse_nul_paths(&output.stdout))
}

fn git_check_ignore(worktree_root: &Path, paths: &[&str]) -> Result<HashSet<String>, ()> {
    let output = Command::new("git")
        .arg("-C")
        .arg(worktree_root)
        // No `-z`: Git only accepts it together with `--stdin`, and the
        // locked spawn closes stdin. One path per line instead.
        .args(["-c", "core.quotePath=false"])
        .args(["check-ignore", "--no-index", "--"])
        .args(paths)
        .output_locked()
        .map_err(|_| ())?;

    match output.status.code() {
        Some(0) => parse_line_paths(&output.stdout),
        Some(1) => Ok(HashSet::new()),
        _ => Err(()),
    }
}

/// One path per line. A C-quoted line (a name with a quote, backslash or
/// control character) cannot be matched back to the path that was asked
/// about, so the whole answer is refused rather than read as "not ignored".
fn parse_line_paths(bytes: &[u8]) -> Result<HashSet<String>, ()> {
    let mut paths = HashSet::new();
    for line in String::from_utf8_lossy(bytes).lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if line.starts_with('"') {
            return Err(());
        }
        paths.insert(line.to_string());
    }
    Ok(paths)
}

fn parse_nul_paths(bytes: &[u8]) -> HashSet<String> {
    bytes
        .split(|&b| b == 0)
        .filter(|chunk| !chunk.is_empty())
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect()
}
