// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A checkout whose branch moved without it.
//!
//! A landing moves the target branch and then the files of every checkout that
//! has it. Cut off in between, it leaves a checkout with the files from before,
//! where the next commit takes the landing back. Asked again, the same landing
//! finds its commit on the target. So before it calls itself done, and before a
//! lane is removed for it, the checkouts are looked at.

use crate::engine::git_cli::{git_captured, git_text};
use crate::harness::policy::shell_quote;
use crate::ipc_error::CommandError;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// How many earlier tips of the target are compared.
const EARLIER_TIPS: &str = "--max-count=20";

/// How many files one message names.
const NAMED_FILES: usize = 20;

/// The checkout that stayed behind, and why it is taken for one.
pub(crate) struct LeftBehind {
    pub(crate) path: PathBuf,
    pub(crate) message: String,
}

/// A file as a tree or the index has it: its mode and its object.
type Entry = (String, String);

/// `git diff-index --raw -z` and its like: each path with both sides.
fn raw_changes(
    dir: &Path,
    args: &[&str],
) -> Result<HashMap<Vec<u8>, (Entry, Entry)>, CommandError> {
    let run = git_captured(dir, args)?.require_complete("git diff")?;
    if run.status_code != 0 {
        return Err(CommandError::plain(format!(
            "git {} exited {}: {}",
            args.join(" "),
            run.status_code,
            String::from_utf8_lossy(&run.stderr).trim()
        )));
    }
    let mut fields = run.stdout.split(|byte| *byte == 0);
    let mut changes = HashMap::new();
    while let (Some(sides), Some(path)) = (fields.next(), fields.next()) {
        let sides = String::from_utf8_lossy(sides);
        let words: Vec<&str> = sides.trim_start_matches(':').split(' ').collect();
        let [old_mode, new_mode, old, new, _] = words[..] else {
            return Err(CommandError::plain(format!(
                "git {} answered with {sides:?}",
                args.join(" ")
            )));
        };
        changes.insert(
            path.to_vec(),
            (
                (old_mode.to_string(), old.to_string()),
                (new_mode.to_string(), new.to_string()),
            ),
        );
    }
    Ok(changes)
}

/// The commits `target` was at before it came to `tip`.
fn earlier_tips(repo: &Path, target: &str, tip: &str) -> Result<Vec<String>, CommandError> {
    let refname = format!("refs/heads/{target}");
    let mut tips: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::from([tip.to_string()]);
    let on_the_way = git_text(
        repo,
        &["rev-list", "--first-parent", EARLIER_TIPS, tip, "--"],
    )?;
    let recorded = git_text(repo, &["rev-list", "-g", EARLIER_TIPS, &refname, "--"])?;
    for oid in on_the_way.lines().chain(recorded.lines()) {
        // What was reset away is no earlier state of this tip: its files being
        // staged is what `git reset --soft` is for.
        if seen.insert(oid.to_string())
            && crate::engine::merge_tree::is_ancestor(repo, oid, tip)
                .map_err(|_| CommandError::plain(format!("{oid} could not be compared")))?
        {
            tips.push(oid.to_string());
        }
    }
    Ok(tips)
}

/// What a person can do about it. The command names each file, as it is spelled,
/// so that nothing else they staged or changed there is touched.
fn advice(target: &str, checkout: &Path, old: &BTreeSet<String>) -> String {
    let named: Vec<String> = old
        .iter()
        .take(NAMED_FILES)
        .map(|file| shell_quote(file))
        .collect();
    let more = match old.len() - named.len() {
        0 => String::new(),
        more => format!(" {more} more are left then; try again and they are named."),
    };
    format!(
        "{target} is checked out in {}, where {} file(s) are from before {target} last moved. A \
         commit there would take that back, so nothing was removed. First save what is yours in \
         these files, because this replaces them: `git -C {} --literal-pathspecs restore --staged \
         --worktree -- {}`.{more}",
        checkout.display(),
        old.len(),
        shell_quote(&checkout.to_string_lossy()),
        named.join(" "),
    )
}

/// The first checkout of `target`, now at `tip`, whose index still has a file
/// as an earlier tip had it. Changes of the person's own are not that, unless
/// they stage exactly the earlier file.
pub(crate) fn checkout_left_behind(
    repo: &Path,
    target: &str,
    tip: &str,
) -> Result<Option<LeftBehind>, CommandError> {
    let mut earlier: Option<Vec<String>> = None;
    for entry in crate::engine::worktree::read_worktree_entries(repo)? {
        let path = PathBuf::from(&entry.path);
        if entry.branch.as_deref() != Some(target) || !path.is_dir() {
            continue;
        }
        let staged = raw_changes(
            &path,
            &["diff-index", "--cached", "--raw", "-z", "--no-renames", tip],
        )?;
        if staged.is_empty() {
            continue;
        }
        if earlier.is_none() {
            earlier = Some(earlier_tips(repo, target, tip)?);
        }
        let mut old = BTreeSet::new();
        for before in earlier.iter().flatten() {
            let since = raw_changes(
                repo,
                &[
                    "diff-tree",
                    "-r",
                    "--raw",
                    "-z",
                    "--no-renames",
                    before,
                    tip,
                ],
            )?;
            old.extend(since.into_iter().filter_map(|(file, (was, _))| {
                let (_, in_the_index) = staged.get(&file)?;
                (*in_the_index == was).then(|| String::from_utf8_lossy(&file).into_owned())
            }));
        }
        if !old.is_empty() {
            return Ok(Some(LeftBehind {
                message: advice(target, &path, &old),
                path,
            }));
        }
    }
    Ok(None)
}
