// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What has to be known about a branch before its commits are replaced, for the
//! automatic restack, the Restack button, and undoing either.
//!
//! Every answer that could not be had is an error, never "no".

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use crate::engine::git_cli::{git_captured, git_text, resolve_git_common_dir};
use crate::ipc_error::CommandError;

/// A file in which Git keeps the state of an operation is a few lines long.
const STATE_FILE_CAP: u64 = 4 * 1024 * 1024;
/// Commits named one by one before the rest is only counted.
const NAMED_COMMITS: usize = 8;

/// Branches that a rebase or bisect in any worktree has taken over, each with
/// what is going on and where.
///
/// Git lists such a worktree as detached, so by the list alone the branch is
/// checked out nowhere. When the operation ends it writes the branch again: a
/// rewrite in between is overwritten, or makes `rebase --continue` fail. These
/// are the files Git itself looks at before it lets a branch be moved.
pub(crate) fn branches_in_an_operation(
    repo: &Path,
) -> Result<HashMap<String, String>, CommandError> {
    let common = resolve_git_common_dir(repo)?;
    let mut git_dirs = vec![common.clone()];
    let linked = common.join("worktrees");
    match std::fs::read_dir(&linked) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(|e| format!("cannot read {}: {e}", linked.display()))?;
                git_dirs.push(entry.path());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot read {}: {e}", linked.display()).into()),
    }

    let mut busy = HashMap::new();
    for dir in &git_dirs {
        let mut found = Vec::new();
        for (file, what) in [
            ("rebase-merge/head-name", "rebase"),
            ("rebase-apply/head-name", "rebase"),
            ("BISECT_START", "bisect"),
        ] {
            if let Some(text) = state_file(&dir.join(file))? {
                found.extend(text.lines().next().map(|line| (line.to_string(), what)));
            }
        }
        // Three lines each: the ref, its old commit, its new one.
        if let Some(text) = state_file(&dir.join("rebase-merge/update-refs"))? {
            let refs = text.lines().step_by(3);
            found.extend(refs.map(|line| (line.to_string(), "rebase")));
        }
        for (name, what) in found {
            let name = name.trim();
            let short = name.strip_prefix("refs/heads/").unwrap_or(name);
            let place = if *dir == common {
                "the main checkout".to_string()
            } else {
                worktree_path(dir).display().to_string()
            };
            busy.entry(short.to_string()).or_insert_with(|| {
                format!("a {what} in {place} is still working on it. Finish or abort that first")
            });
        }
    }
    Ok(busy)
}

/// Why `branch` may not be touched while an operation has it, if one does.
pub(crate) fn operation_on(repo: &Path, branch: &str) -> Result<Option<String>, CommandError> {
    Ok(branches_in_an_operation(repo)?.remove(branch))
}

fn state_file(path: &Path) -> Result<Option<String>, CommandError> {
    let unreadable = |e: std::io::Error| format!("cannot read {}: {e}", path.display());
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(unreadable(e).into()),
    };
    let mut bytes = Vec::new();
    file.take(STATE_FILE_CAP + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() as u64 > STATE_FILE_CAP {
        return Err(format!("{} is too large to be read", path.display()).into());
    }
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// The checkout that belongs to the linked worktree's Git directory `dir`.
fn worktree_path(dir: &Path) -> PathBuf {
    let link = state_file(&dir.join("gitdir")).ok().flatten();
    let checkout = link
        .as_deref()
        .and_then(|text| Path::new(text.trim()).parent());
    checkout.unwrap_or(dir).to_path_buf()
}

/// Where `branch` has been pushed to, as far as this clone knows.
///
/// A remote-tracking branch of that name counts, even when it points elsewhere:
/// that is what amending after a push looks like. So does an upstream, which is
/// all there is in a single-branch clone, unless it is `onto` or the default
/// branch: `git worktree add -b x <path> origin/main` sets that one, and nothing
/// was pushed. When the default branch is not known, any upstream counts.
///
/// A push without `-u` from a single-branch clone leaves no trace to find.
pub(crate) fn pushed_as(
    repo: &Path,
    branch: &str,
    onto: &str,
) -> Result<Option<String>, CommandError> {
    let config = crate::engine::git_reader::config_snapshot_fresh(repo)?;
    let setting = |var: &str| config.get(&format!("branch.{branch}.{var}"));
    if let (Some(remote), Some(merge)) = (setting("remote"), setting("merge")) {
        let merge = merge.strip_prefix("refs/heads/").unwrap_or(merge);
        if remote != "." {
            let shown = format!("{remote}/{merge}");
            let is_default = |name: &str| {
                crate::engine::git_writer::is_default_branch(repo, name).unwrap_or(false)
            };
            let only_followed =
                merge != branch && (merge == onto || is_default(merge) || is_default(&shown));
            if !only_followed {
                return Ok(Some(shown));
            }
        }
    }
    let remotes = config
        .keys()
        .filter_map(|key| key.strip_prefix("remote.")?.rsplit_once('.'))
        .map(|(remote, _)| format!("refs/remotes/{remote}/{branch}"));
    let tracked = git_text(
        repo,
        &["for-each-ref", "--format=%(refname)", "refs/remotes"],
    )?;
    let tracked: std::collections::HashSet<&str> = tracked.lines().collect();
    // The remote may be gone from the configuration while its branches are not.
    let mut unconfigured = tracked.iter().filter(|name| {
        let rest = name.strip_prefix("refs/remotes/").unwrap_or(name);
        matches!(rest.split_once('/'), Some((_, rest)) if rest == branch)
    });
    let found = remotes
        .into_iter()
        .find(|name| tracked.contains(name.as_str()))
        .or_else(|| unconfigured.next().map(|name| name.to_string()));
    Ok(found.map(|name| name.trim_start_matches("refs/remotes/").to_string()))
}

/// Why the commits of `branch` after `base` count as published, if they do:
/// it has been pushed, or some of them are on a remote under another name.
pub(crate) fn published(
    repo: &Path,
    branch: &str,
    onto: &str,
    base: &str,
    tip: &str,
) -> Result<Option<String>, CommandError> {
    if let Some(at) = pushed_as(repo, branch, onto)? {
        return Ok(Some(format!("it is already pushed, to {at}")));
    }
    Ok(on_a_remote(repo, base, tip)?.then(|| "some of its commits are already on a remote".into()))
}

/// Whether any commit of `base..tip` is on a remote, whatever the branch there.
pub(crate) fn on_a_remote(repo: &Path, base: &str, tip: &str) -> Result<bool, CommandError> {
    let range = format!("{base}..{tip}");
    let count = |args: &[&str]| -> Result<u64, CommandError> {
        git_text(repo, args)?
            .trim()
            .parse()
            .map_err(|_| CommandError::from("git rev-list did not answer with a count"))
    };
    let all = count(&["rev-list", "--count", &range])?;
    let local_only = count(&["rev-list", "--count", &range, "--not", "--remotes"])?;
    Ok(local_only < all)
}

/// How many commits of `base..tip` are signed. `git replay` copies them without
/// the signature. Read from the commits themselves, so no key program runs.
pub(crate) fn signed_commits(repo: &Path, base: &str, tip: &str) -> Result<usize, CommandError> {
    let range = format!("{base}..{tip}");
    let run = git_captured(repo, &["rev-list", "--header", &range, "--"])?
        .require_complete("git rev-list")?;
    if !run.success {
        return Err("git rev-list could not read the commits".into());
    }
    Ok(run
        .stdout
        .split(|&byte| byte == 0)
        .filter(|commit| {
            commit
                .split(|&byte| byte == b'\n')
                .take_while(|line| !line.is_empty())
                .any(|line| line.starts_with(b"gpgsig"))
        })
        .count())
}

/// The commits that `selection`, arguments for `git rev-list`, picks: named one
/// by one, or the first few and how many there are. `None` when it picks none.
pub(crate) fn name_commits(
    repo: &Path,
    selection: &[&str],
) -> Result<Option<(usize, String)>, CommandError> {
    let mut args = vec!["rev-list", "--no-commit-header", "--format=%h %s"];
    args.extend(selection);
    args.push("--");
    let listed = git_text(repo, &args)?;
    let lines: Vec<&str> = listed.lines().collect();
    if lines.is_empty() {
        return Ok(None);
    }
    let mut named = lines
        .iter()
        .take(NAMED_COMMITS)
        .map(|line| format!("\"{line}\""))
        .collect::<Vec<_>>()
        .join(", ");
    if lines.len() > NAMED_COMMITS {
        named.push_str(&format!(" and {} more", lines.len() - NAMED_COMMITS));
    }
    Ok(Some((lines.len(), named)))
}

#[cfg(test)]
#[path = "restack_facts_tests.rs"]
pub(super) mod tests;
