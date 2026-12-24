// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Clearing the stash list, and bringing it back.
//!
//! The list belongs to the repository, so clearing it takes the stashes of
//! every worktree. Before that, all of them are saved under one ref below
//! [`BACKUPS`]: a chain of commits, one for each stash, oldest first. Such a
//! commit has the stash's message, the stash itself as its last parent and the
//! commit before it as the first. The ref keeps every stash from being
//! collected, and one read of the chain gives the list again, in its order.
//!
//! Nothing is cleared unless that backup was read back and is the list. What
//! deletes the list names its newest stash, so git leaves the list alone when
//! another one is on top by then. Only commits found in such a chain are ever
//! put back on the list.

use super::git_cli::{git_text, git_text_capped, validate_repo};
use super::git_writer::{
    absent_oid_for_len, is_full_oid, repo_mutation_lock, worktree_mutation_lock,
};
use super::stash::{list_in, stale, StashEntry, StashList, MAX_STASH_ENTRIES, STALE_STACK_HINT};
use crate::engine::stash::refuse_symbolic_list;
use crate::harness::{GateArgv, HostCommand};
use crate::ipc_error::CommandError;
use serde::Serialize;
use std::collections::HashSet;
use std::path::Path;
use std::sync::PoisonError;

/// Where the backups are.
pub(crate) const BACKUPS: &str = "refs/gitpulse/stash-backup/";

/// Backups shown at most, the newest ones.
const MAX_SHOWN: usize = 10;
const MAX_BACKUP_BYTES: usize = 2 * 1024 * 1024;

/// A stash as a backup has it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Saved {
    oid: String,
    subject: String,
}

/// One backup, for the button that brings it back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StashBackup {
    pub reference: String,
    /// When it was made, in seconds since the epoch.
    pub taken_at: i64,
    pub count: usize,
    /// How many of its stashes are not on the list now.
    pub missing: usize,
    /// Why it cannot be read, when it cannot.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StashBackups {
    /// The newest first.
    pub backups: Vec<StashBackup>,
    /// There are more than are shown.
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StashesCleared {
    pub count: usize,
    pub backup: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StashesBroughtBack {
    pub count: usize,
}

type Judge<'a, V> = &'a mut dyn FnMut(&GateArgv<'_>) -> Result<V, CommandError>;

/// Clears the stash list, which the person saw as `expected_oids`, newest first.
///
/// `judge` is asked about every line that writes, each right before it runs. The
/// list is compared once more after it allowed the last one, and git compares
/// its newest stash as it deletes the list: a stash that somebody else made
/// meanwhile is not in the backup.
pub fn clear_with<V>(
    repo_path: &str,
    expected_oids: &[String],
    judge: Judge<'_, V>,
) -> Result<(V, StashesCleared), CommandError> {
    let repo = validate_repo(repo_path)?;
    // Canonical lock order: per-worktree lock before common-directory lock.
    let worktree_lock = worktree_mutation_lock(&repo);
    let _worktree_guard = worktree_lock.lock().unwrap_or_else(PoisonError::into_inner);
    let lock = repo_mutation_lock(&repo);
    let _guard = lock.lock().unwrap_or_else(PoisonError::into_inner);

    refuse_symbolic_list(&repo)?;
    let stack = list_in(&repo)?;
    refuse_another_list(&stack, expected_oids)?;
    let backup = back_up(&repo, &stack.entries, judge).map_err(|e| {
        e.wrap(|why| format!("Nothing was cleared, because the backup could not be made: {why}"))
    })?;
    // It names the newest stash the person saw, and means `refs/stash` itself.
    let clear = HostCommand::git(["update-ref", "--no-deref", "-d", "refs/stash"])
        .oid(&stack.entries[0].oid);
    let verdict = judge(&clear.line())?;
    refuse_another_list(&list_in(&repo)?, expected_oids)?;
    delete_list(&repo, &clear, expected_oids)?;
    Ok((
        verdict,
        StashesCleared {
            count: stack.entries.len(),
            backup,
        },
    ))
}

/// Runs `clear`. Git refuses it and deletes nothing when the newest stash is not
/// the one it names, which is then told as what it is.
fn delete_list(
    repo: &Path,
    clear: &HostCommand,
    expected_oids: &[String],
) -> Result<(), CommandError> {
    let Err(error) = git_text(repo, &clear.args()) else {
        return Ok(());
    };
    if let Ok(now) = list_in(repo) {
        refuse_another_list(&now, expected_oids)?;
    }
    Err(error)
}

/// Refuses unless `stack` is the whole list and what the person saw.
fn refuse_another_list(stack: &StashList, expected_oids: &[String]) -> Result<(), CommandError> {
    if stack.truncated {
        return Err(format!(
            "Nothing was cleared, because the stash list could not be read as a whole, and a \
             backup has to hold all of it. At most {MAX_STASH_ENTRIES} stashes can be cleared \
             here at once."
        )
        .into());
    }
    if stack.entries.is_empty() {
        return Err(stale(format!(
            "The stash list is already empty. {STALE_STACK_HINT}"
        )));
    }
    let same = stack.entries.len() == expected_oids.len()
        && stack
            .entries
            .iter()
            .zip(expected_oids)
            .all(|(entry, expected)| entry.oid.eq_ignore_ascii_case(expected));
    if same {
        Ok(())
    } else {
        Err(stale(format!(
            "The stash list is not the one you were shown, so nothing was cleared. \
             {STALE_STACK_HINT}"
        )))
    }
}

/// Saves `entries` under a ref of their own, reads that back, and gives its name.
fn back_up<V>(
    repo: &Path,
    entries: &[StashEntry],
    judge: Judge<'_, V>,
) -> Result<String, CommandError> {
    let mut run = |command: HostCommand| -> Result<String, CommandError> {
        judge(&command.line())?;
        Ok(git_text(repo, &command.args())?.trim().to_owned())
    };
    let mut tip: Option<String> = None;
    for entry in entries.iter().rev() {
        let tree = format!("{}^{{tree}}", entry.oid);
        let tree = git_text(repo, &["rev-parse", "--verify", "--quiet", &tree])?;
        let mut commit = HostCommand::git(["commit-tree"]).oid(tree.trim());
        if let Some(before) = &tip {
            commit = commit.word("-p").oid(before);
        }
        let saved = run(commit
            .word("-p")
            .oid(&entry.oid)
            .text_for("-m", &entry.subject))?;
        if !is_full_oid(&saved) {
            return Err(format!("git commit-tree did not name a commit ({saved})").into());
        }
        tip = Some(saved);
    }
    let tip = tip.ok_or("there is no stash to save")?;
    let reference = format!(
        "{BACKUPS}{}-{}",
        crate::ledger::ids::now_millis(),
        &tip[..12]
    );
    run(HostCommand::git(["update-ref"])
        .reference(&reference)
        .oid(&tip)
        .oid(absent_oid_for_len(tip.len())))?;

    let list: Vec<Saved> = entries
        .iter()
        .map(|entry| Saved {
            oid: entry.oid.clone(),
            subject: entry.subject.clone(),
        })
        .collect();
    if read_backup(repo, &reference)? != list {
        return Err(format!("the backup {reference} does not read back as the stash list").into());
    }
    Ok(reference)
}

/// The stashes of a backup, newest first.
fn read_backup(repo: &Path, reference: &str) -> Result<Vec<Saved>, CommandError> {
    let (raw, incomplete) = git_text_capped(
        repo,
        &[
            "log",
            "--first-parent",
            "--no-show-signature",
            "-z",
            "-n",
            &MAX_STASH_ENTRIES.to_string(),
            "--format=%P%x00%s",
            reference,
            "--",
        ],
        MAX_BACKUP_BYTES,
    )?;
    let whole = parse_backup(&raw).filter(|_| incomplete.is_none());
    whole.ok_or_else(|| format!("The backup {reference} is not a complete list of stashes").into())
}

/// `raw` holds the parents and the message of each commit of the chain. Its
/// oldest commit has one parent, the stash, and the history behind that is not
/// the backup's any more. `None` when that end is not there.
fn parse_backup(raw: &str) -> Option<Vec<Saved>> {
    let fields: Vec<&str> = raw.split('\0').collect();
    let mut saved = Vec::new();
    for [parents, subject] in fields.as_chunks::<2>().0 {
        let parents: Vec<&str> = parents.split_whitespace().collect();
        let (oid, last) = match parents.as_slice() {
            [stash] => (*stash, true),
            [_, stash] => (*stash, false),
            _ => return None,
        };
        if !is_full_oid(oid) {
            return None;
        }
        saved.push(Saved {
            oid: oid.to_owned(),
            subject: subject.trim().to_owned(),
        });
        if last {
            return Some(saved);
        }
    }
    None
}

/// What `saved` has that is not on the list, oldest first, each stash once.
fn missing<'a>(saved: &'a [Saved], stack: &StashList) -> Vec<&'a Saved> {
    let mut there: HashSet<String> = stack
        .entries
        .iter()
        .map(|entry| entry.oid.to_ascii_lowercase())
        .collect();
    saved
        .iter()
        .rev()
        .filter(|stash| there.insert(stash.oid.to_ascii_lowercase()))
        .collect()
}

/// Whether `reference` has a name [`back_up`] gives: digits, `a` to `f` and `-`
/// after [`BACKUPS`]. The app shows these names in a line to copy.
fn is_backup_name(reference: &str) -> bool {
    reference.strip_prefix(BACKUPS).is_some_and(|name| {
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
    })
}

/// The backups of this repository, the newest first. A ref with another name is
/// not one, and does not count towards those shown.
pub fn backups(repo_path: &str) -> Result<StashBackups, CommandError> {
    let repo = validate_repo(repo_path)?;
    let (listed, incomplete) = git_text_capped(
        &repo,
        &[
            "for-each-ref",
            "--sort=-refname",
            "--format=%(refname) %(creatordate:unix)",
            BACKUPS,
        ],
        MAX_BACKUP_BYTES,
    )?;
    let refs: Vec<(&str, i64)> = listed
        .lines()
        .filter_map(|line| line.split_once(' '))
        .filter(|(reference, _)| is_backup_name(reference))
        .take(MAX_SHOWN + 1)
        .map(|(reference, taken_at)| (reference, taken_at.trim().parse().unwrap_or(0)))
        .collect();
    let mut found = StashBackups {
        backups: Vec::new(),
        truncated: refs.len() > MAX_SHOWN || incomplete.is_some(),
    };
    if refs.is_empty() {
        return Ok(found);
    }
    let stack = list_in(&repo)?;
    for (reference, taken_at) in refs.into_iter().take(MAX_SHOWN) {
        let read = read_backup(&repo, reference);
        found.backups.push(StashBackup {
            reference: reference.to_owned(),
            taken_at,
            count: read.as_ref().map_or(0, Vec::len),
            missing: read
                .as_ref()
                .map_or(0, |saved| missing(saved, &stack).len()),
            problem: read.err().map(CommandError::into_message),
        });
    }
    Ok(found)
}

/// Puts the stashes of the backup `reference` that are not on the list back on
/// it, in their order and with their messages. The backup stays.
pub fn bring_back_with<V>(
    repo_path: &str,
    reference: &str,
    judge: Judge<'_, V>,
) -> Result<(V, StashesBroughtBack), CommandError> {
    let repo = validate_repo(repo_path)?;
    if !is_backup_name(reference) {
        return Err("This is not a backup of the stash list".into());
    }
    let worktree_lock = worktree_mutation_lock(&repo);
    let _worktree_guard = worktree_lock.lock().unwrap_or_else(PoisonError::into_inner);
    let lock = repo_mutation_lock(&repo);
    let _guard = lock.lock().unwrap_or_else(PoisonError::into_inner);

    refuse_symbolic_list(&repo)?;
    let saved = read_backup(&repo, reference)?;
    let stack = list_in(&repo)?;
    if stack.truncated {
        return Err(format!(
            "The stash list could not be read as a whole, so nothing was put back. The stashes \
             are still in {reference}"
        )
        .into());
    }
    let wanted = missing(&saved, &stack);
    let mut verdict = None;
    for (done, stash) in wanted.iter().enumerate() {
        let store = HostCommand::git(["stash", "store"])
            .text_for("-m", &stash.subject)
            .stash_entry(&stash.oid);
        let stored = judge(&store.line()).and_then(|allowed| {
            refuse_symbolic_list(&repo)?;
            git_text(&repo, &store.args())?;
            Ok(allowed)
        });
        verdict = Some(stored.map_err(|e| {
            e.wrap(|why| {
                format!(
                    "{done} of {} stashes were put back. All of them are still in {reference}: \
                     {why}",
                    wanted.len()
                )
            })
        })?);
    }
    let Some(verdict) = verdict else {
        return Err(stale(format!(
            "Every stash of this backup is on the list already. {STALE_STACK_HINT}"
        )));
    };
    let not_shown = missing(&saved, &list_in(&repo)?).len();
    if not_shown > 0 {
        return Err(format!(
            "{not_shown} of {} stashes were put back but the list does not show them. They are \
             still in {reference}",
            wanted.len()
        )
        .into());
    }
    Ok((
        verdict,
        StashesBroughtBack {
            count: wanted.len(),
        },
    ))
}

#[cfg(test)]
#[path = "stash_clear_tests.rs"]
mod tests;
