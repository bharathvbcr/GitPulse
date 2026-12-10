//! Git `.gitignore` and tracking status checker for `.env*` files.
//!
//! Never guesses when Git cannot be queried: any Git failure is returned as
//! [`GitIgnoreStatus::Unverified`] with an explicit error reason.

use crate::engine::git_cli::git;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitIgnoreStatus {
    Ignored,
    Unignored,
    Tracked,
    Unverified,
}

#[derive(Debug, Clone)]
pub struct WorktreeGitStatus {
    pub statuses: HashMap<String, GitIgnoreStatus>,
    pub error: Option<String>,
}

/// Evaluates `.gitignore` / tracking status for a set of worktree-relative paths.
///
/// Uses `git ls-files -z --cached` and `git ls-files -z --others --ignored
/// --exclude-standard` scoped to the candidate paths so it stays fast even in
/// large repositories.
pub fn check_gitignore_statuses(
    worktree_root: &Path,
    relative_paths: &[String],
) -> WorktreeGitStatus {
    if relative_paths.is_empty() {
        return WorktreeGitStatus {
            statuses: HashMap::new(),
            error: None,
        };
    }

    let mut tracked_args = vec!["ls-files", "-z", "--cached", "--"];
    tracked_args.extend(relative_paths.iter().map(String::as_str));

    let tracked = match git(worktree_root, &tracked_args) {
        Ok(bytes) => parse_nul_paths(&bytes),
        Err(err) => {
            return unverified_all(
                relative_paths,
                format!("git ls-files --cached failed: {}", err.message()),
            );
        }
    };

    let mut ignored_args = vec![
        "ls-files",
        "-z",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--",
    ];
    ignored_args.extend(relative_paths.iter().map(String::as_str));

    let ignored = match git(worktree_root, &ignored_args) {
        Ok(bytes) => parse_nul_paths(&bytes),
        Err(err) => {
            return unverified_all(
                relative_paths,
                format!(
                    "git check-ignore / ls-files --ignored failed: {}",
                    err.message()
                ),
            );
        }
    };

    let mut statuses = HashMap::with_capacity(relative_paths.len());
    for rel in relative_paths {
        let status = if tracked.contains(rel) {
            GitIgnoreStatus::Tracked
        } else if ignored.contains(rel) {
            GitIgnoreStatus::Ignored
        } else {
            GitIgnoreStatus::Unignored
        };
        statuses.insert(rel.clone(), status);
    }

    WorktreeGitStatus {
        statuses,
        error: None,
    }
}

fn unverified_all(relative_paths: &[String], reason: String) -> WorktreeGitStatus {
    let statuses = relative_paths
        .iter()
        .map(|rel| (rel.clone(), GitIgnoreStatus::Unverified))
        .collect();
    WorktreeGitStatus {
        statuses,
        error: Some(reason),
    }
}

fn parse_nul_paths(bytes: &[u8]) -> HashSet<String> {
    bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}
