// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What has to be known about a branch before its commits are replaced, for the
//! automatic restack, the Restack button, and undoing either.
//!
//! Every answer that could not be had is an error, never "no".

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use crate::engine::git_cli::{
    git_captured, git_captured_with_stdin, git_text, resolve_git_common_dir,
};
use crate::harness::policy::shell_quote;
use crate::ipc_error::CommandError;

/// A file in which Git keeps the state of an operation is a few lines long.
const STATE_FILE_CAP: u64 = 4 * 1024 * 1024;
/// Starts the part of a refusal that says what a person can do in a terminal. An
/// agent does not get that part: see [`reason_only`].
pub(crate) const BY_HAND: &str = " By hand: ";
/// Commits named one by one before the rest is only counted.
const NAMED_COMMITS: usize = 8;

/// A refusal for an agent: why, without a command it could run instead.
pub(crate) fn reason_only(refusal: &str) -> String {
    let why = refusal.split(BY_HAND).next().unwrap_or(refusal).trim_end();
    let end = if why.ends_with('.') { "" } else { "." };
    format!("{why}{end} A person decides this in Waylode.")
}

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
                let path = entry.path();
                match std::fs::metadata(&path) {
                    Ok(is) if is.is_dir() => git_dirs.push(path),
                    // Finder leaves a `.DS_Store` here.
                    Ok(_) => {}
                    // Removed since the folder was listed.
                    Err(_) if gone(&path) => {}
                    Err(e) => return Err(format!("cannot read {}: {e}", path.display()).into()),
                }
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

/// Whether nothing at all is at `path`, not even a link that leads nowhere.
fn gone(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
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

/// A remote, and under which names this clone keeps its branches.
struct Remote {
    name: String,
    /// What a fetch takes, and the name it gets here. Either both have a `*` or none.
    follows: Vec<(String, String)>,
    /// What a fetch leaves out (`^refs/heads/tmp/*`).
    leaves_out: Vec<String>,
}

const HEADS: &str = "refs/heads/";

/// `name` as `pattern` sees it: what its `*` stands for, or nothing without one.
fn matched<'a>(pattern: &str, name: &'a str) -> Option<&'a str> {
    match pattern.split_once('*') {
        Some((before, after)) => name.strip_prefix(before)?.strip_suffix(after),
        None => (pattern == name).then_some(""),
    }
}

impl Remote {
    /// The ref that a push of `branch` to this remote leaves here, whether it is there
    /// or not. `None` when a push would leave none that could be told from a branch of
    /// this clone: then nobody can say whether it was pushed.
    fn trace_of(&self, branch: &str) -> Option<String> {
        let full = format!("{HEADS}{branch}");
        if self.leaves_out.iter().any(|p| matched(p, &full).is_some()) {
            return None;
        }
        self.follows
            .iter()
            .find_map(|(from, to)| Some(to.replacen('*', matched(from, &full)?, 1)))
            .filter(|trace| !trace.starts_with(HEADS))
    }

    fn cannot_tell(&self, branch: &str) -> CommandError {
        let name = &self.name;
        format!(
            "whether '{branch}' was pushed to '{name}' cannot be told, because this clone does not \
             follow that branch there.{BY_HAND}`git config --add {} {}` and then `git fetch {}` \
             follow all of them",
            shell_quote(&format!("remote.{name}.fetch")),
            shell_quote(&format!("+refs/heads/*:refs/remotes/{name}/*")),
            shell_quote(name)
        )
        .into()
    }
}

/// Every configured remote. Its `fetch` setting can be there several times, so it is
/// read from Git itself and not from a map of the settings.
fn remotes(repo: &Path) -> Result<Vec<Remote>, CommandError> {
    let args = [
        "config",
        "-z",
        "--get-regexp",
        r"^remote\..+\.(url|pushurl|fetch)$",
    ];
    let run = git_captured(repo, &args)?.require_complete("git config")?;
    match run.status_code {
        0 => {}
        1 => return Ok(Vec::new()),
        code => return Err(format!("git config exited {code}").into()),
    }
    let text = std::str::from_utf8(&run.stdout)
        .map_err(|_| CommandError::from("the settings of the remotes are not UTF-8"))?;
    // A name without `refs/` is a branch.
    let full = |name: &str| match name {
        "" | "HEAD" => name.to_string(),
        _ if name.starts_with("refs/") => name.to_string(),
        _ => format!("{HEADS}{name}"),
    };
    let mut remotes: Vec<Remote> = Vec::new();
    for entry in text.split_terminator('\0') {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        let Some((name, setting)) = key
            .strip_prefix("remote.")
            .and_then(|rest| rest.rsplit_once('.'))
        else {
            continue;
        };
        let at = remotes.iter().position(|remote| remote.name == name);
        let at = at.unwrap_or_else(|| {
            remotes.push(Remote {
                name: name.to_string(),
                follows: Vec::new(),
                leaves_out: Vec::new(),
            });
            remotes.len() - 1
        });
        if setting != "fetch" {
            continue;
        }
        if let Some(left_out) = value.strip_prefix('^') {
            remotes[at].leaves_out.push(full(left_out));
        } else if let Some((from, to)) = value.trim_start_matches('+').split_once(':') {
            // Without a name on this side nothing is kept.
            if !to.is_empty() && from.contains('*') == to.contains('*') {
                remotes[at].follows.push((full(from), full(to)));
            }
        }
    }
    Ok(remotes)
}

/// Where `branch`, whose own commits start after `base`, has been pushed to, as
/// far as this clone knows.
///
/// A remote-tracking branch of that name counts, even when it points elsewhere:
/// that is what amending after a push looks like. So does an upstream, which is
/// all there is in a single-branch clone, unless it is `onto` or the default
/// branch: `git worktree add -b x <path> origin/main` sets that one, and nothing
/// was pushed. An upstream of another name is not a push either while it has none
/// of the branch's own commits: that is what `git checkout -b x origin/parent`
/// sets. When none of this can be told, the upstream counts.
///
/// Where a push leaves its trace is what the remote's `fetch` settings say. A remote
/// that would leave none for this branch, as in a clone that follows one other branch
/// only, is an error: nobody can tell. A push to an address instead of a remote leaves
/// no trace anywhere, and is not found.
pub(crate) fn pushed_as(
    repo: &Path,
    branch: &str,
    onto: &str,
    base: &str,
) -> Result<Option<String>, CommandError> {
    let config = crate::engine::git_reader::config_snapshot_fresh(repo)?;
    let remotes = remotes(repo)?;
    let setting = |var: &str| config.get(&format!("branch.{branch}.{var}"));
    if let (Some(remote), Some(merge)) = (setting("remote"), setting("merge")) {
        let merge = merge.strip_prefix("refs/heads/").unwrap_or(merge);
        if remote != "." {
            let shown = format!("{remote}/{merge}");
            let is_default = |name: &str| {
                crate::engine::git_writer::is_default_branch(repo, name).unwrap_or(false)
            };
            let is_below = || {
                let known = remotes.iter().find(|known| known.name == *remote);
                let tracking = known
                    .and_then(|known| known.trace_of(merge))
                    .unwrap_or_else(|| format!("refs/remotes/{shown}"));
                let run = git_captured(repo, &["merge-base", "--is-ancestor", &tracking, base]);
                run.is_ok_and(|run| run.status_code == 0)
            };
            let only_followed = merge != branch
                && (merge == onto || is_default(merge) || is_default(&shown) || is_below());
            if !only_followed {
                return Ok(Some(shown));
            }
        }
    }
    let traces: Vec<Option<String>> = remotes.iter().map(|r| r.trace_of(branch)).collect();
    let mut args = vec!["for-each-ref", "--format=%(refname)", "refs/remotes"];
    args.extend(traces.iter().flatten().map(String::as_str));
    let kept = git_text(repo, &args)?;
    let kept: std::collections::HashSet<&str> = kept.lines().collect();
    // The remote may be gone from the configuration while its branches are not.
    let mut unconfigured = kept.iter().filter(|name| {
        let rest = name.strip_prefix("refs/remotes/").unwrap_or(name);
        matches!(rest.split_once('/'), Some((_, rest)) if rest == branch)
    });
    let found = traces
        .iter()
        .flatten()
        .find(|name| kept.contains(name.as_str()))
        .cloned()
        .or_else(|| unconfigured.next().map(|name| name.to_string()));
    if let Some(name) = found {
        return Ok(Some(name.trim_start_matches("refs/remotes/").to_string()));
    }
    // Only now: a push that is found elsewhere is an answer already.
    match remotes
        .iter()
        .zip(&traces)
        .find(|(_, trace)| trace.is_none())
    {
        Some((remote, _)) => Err(remote.cannot_tell(branch)),
        None => Ok(None),
    }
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
    if let Some(at) = pushed_as(repo, branch, onto, base)? {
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
    // `--remotes` is only where a clone keeps them by default. Tags that are fetched
    // stand beside the ones made here, and say nothing about a push.
    let branches = |from: &str| from.starts_with(HEADS) || matched(from, HEADS).is_some();
    let kept: Vec<String> = remotes(repo)?
        .into_iter()
        .flat_map(|remote| remote.follows)
        .filter(|(from, to)| branches(from) && !branches(to))
        .map(|(_, to)| to)
        .collect();
    // The folder a name with a `*` is in. Too much rather than too little.
    let places = kept.iter().filter_map(|to| match to.split_once('*') {
        Some((before, _)) => before.rsplit_once('/').map(|(folder, _)| folder),
        None => Some(to.as_str()),
    });
    let mut on_remotes = vec!["for-each-ref", "--format=%(objectname)", "refs/remotes"];
    on_remotes.extend(places);
    let mut selection = format!("{range}\n");
    for tip in git_text(repo, &on_remotes)?.lines() {
        selection.push_str(&format!("^{tip}\n"));
    }
    let all = count(&["rev-list", "--count", &range])?;
    let left = git_captured_with_stdin(
        repo,
        &["rev-list", "--count", "--ignore-missing", "--stdin"],
        selection.as_bytes(),
    )?
    .require_complete("git rev-list")?;
    let local_only = String::from_utf8_lossy(&left.stdout)
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|_| left.success)
        .ok_or("git rev-list did not answer with a count")?;
    Ok(local_only < all)
}

/// Whether merging `base` into `onto` would change nothing: all that was done up
/// to `base` is in `onto` already, as after a squash.
pub(crate) fn is_contained(repo: &Path, base: &str, onto: &str) -> Result<bool, CommandError> {
    let run = git_captured(repo, &["merge-tree", "--write-tree", onto, base])?;
    if run.status_code != 0 {
        return Ok(false);
    }
    let tree = git_text(
        repo,
        &["rev-parse", "--verify", &format!("{onto}^{{tree}}")],
    )?;
    let merged = String::from_utf8_lossy(&run.stdout);
    Ok(merged.lines().next().map(str::trim) == Some(tree.trim()))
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
