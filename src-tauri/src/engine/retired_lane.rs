// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Keeps the work of a Best-of-N lane before the lane is taken away.
//!
//! Promoting a winner or cancelling a race removes the other lanes' worktrees
//! and branches. [`save_lane`] first puts what a lane holds under
//! `refs/waylode/retired/<race>/<candidate>/<n>`:
//!
//! - a lane with uncommitted or untracked files: one commit on top of its
//!   `HEAD` that holds them. The commit is made the way a handoff snapshot is
//!   ([`handoff::commit_named_paths`]), so the lane's index, branch and files
//!   are not touched, no `user.name` is needed and no commit hook runs;
//! - a lane without: its `HEAD`;
//! - the branch tip as well, when neither of those contains it.
//!
//! A file staged in one version and edited since is saved as it is in the
//! worktree. Files Git ignores are not saved, and neither is the runtime state
//! that [`user_changed_paths`] leaves out.
//!
//! Every state gets a number of its own and a ref is only ever created, so a
//! later attempt never replaces an earlier one. Nothing in Waylode deletes or
//! pushes these refs; they stay until the person removes them.
//!
//! When anything stands in the way (a file that looks like a secret, a listing
//! that was cut short, a repository inside the lane, a refused ref) nothing is
//! assumed: the answer is an error and the caller leaves the lane alone.

use crate::engine::git_cli::{git_captured, git_text, validate_repo};
use crate::engine::git_writer::validate_ref_name;
use crate::engine::handoff::{self, create_ref_argv, secret_like_reason};
use crate::engine::turn_checkpoint::commit_tree_and_parent;
use crate::engine::worktree::user_changed_paths;
use crate::harness::GateArgv;
use crate::ipc_error::CommandError;
use sha2::{Digest, Sha256};
use std::path::Path;

/// Where the work of retired lanes is kept.
pub const RETIRED_REF_PREFIX: &str = "refs/waylode/retired/";
/// A race or candidate name up to this long is used in the ref as it is.
const MAX_PLAIN_NAME_BYTES: usize = 64;
/// How much of a longer or unusual name stays readable in the ref.
const READABLE_NAME_CHARS: usize = 32;
/// Most uncommitted bytes one lane is saved with. How many files it may have
/// is bounded by the status read (`worktree::MAX_CHANGED_PATHS`).
const MAX_SAVED_BYTES: u64 = 256 * 1024 * 1024;
/// How many files an error names itself.
const NAMED_FILES: usize = 10;
/// Tries to take a number, when others take the same ones at the same time.
const MAX_REF_ATTEMPTS: usize = 8;
const FILES_TRAILER: &str = "Waylode-Files: ";

/// The lane to save.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LaneToSave<'a> {
    pub race_id: &'a str,
    pub candidate_id: &'a str,
    pub branch: &'a str,
    pub worktree_path: &'a str,
    /// The commit the lane started from. A lane that never left it has nothing
    /// to save.
    pub base_oid: &'a str,
}

/// Where a lane's work is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SavedLane {
    /// Every ref that keeps a state of the lane, oldest first.
    pub refs: Vec<String>,
    /// Uncommitted and untracked files in the fullest of them.
    pub files: usize,
}

struct SavedRef {
    number: u32,
    name: String,
    oid: String,
}

/// A commit that has to be reachable before the lane goes.
struct Work {
    oid: String,
    /// The tree and parent of a commit made here. An earlier attempt's commit
    /// with both the same holds the same files under another id.
    made_from: Option<(String, String)>,
}

/// One part of the ref made from a race or candidate name. A short name of
/// lowercase letters, digits, `-` and `_` is used as it is. Any other one is
/// cut down to those and gets a hash of the whole name, so two names never
/// share a ref, not even on a disk that ignores case, and no part can be empty,
/// start with a dot, contain `..` or end in `.lock`.
fn ref_part(name: &str) -> String {
    let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_');
    if !name.is_empty()
        && name.len() <= MAX_PLAIN_NAME_BYTES
        && !name.starts_with('-')
        && name.chars().all(allowed)
    {
        return name.to_string();
    }
    let readable: String = name
        .chars()
        .map(|c| c.to_ascii_lowercase())
        .filter(|c| allowed(*c))
        .take(READABLE_NAME_CHARS)
        .collect();
    let hash =
        Sha256::digest(name.as_bytes())
            .iter()
            .take(8)
            .fold(String::new(), |mut out, byte| {
                use std::fmt::Write;
                let _ = write!(out, "{byte:02x}");
                out
            });
    format!("x{readable}-{hash}")
}

/// The folder of refs that belongs to one lane, with its closing slash.
fn lane_prefix(race_id: &str, candidate_id: &str) -> String {
    format!(
        "{RETIRED_REF_PREFIX}{}/{}/",
        ref_part(race_id),
        ref_part(candidate_id)
    )
}

fn stderr_of(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .trim()
        .chars()
        .take(500)
        .collect()
}

fn resolve_commit(repo: &Path, name: &str) -> Result<String, String> {
    git_text(
        repo,
        &["rev-parse", "--verify", &format!("{name}^{{commit}}")],
    )
    .map(|out| out.trim().to_string())
    .map_err(CommandError::into_message)
}

/// The commit `branch` is at, or `None` when there is no such branch.
fn branch_tip(repo: &Path, branch: &str) -> Result<Option<String>, String> {
    let reference = format!("refs/heads/{branch}");
    let found = git_captured(repo, &["show-ref", "--verify", "--quiet", &reference])
        .map_err(CommandError::into_message)?;
    // `show-ref --verify --quiet` exits 1, silently, for a ref that is not there.
    if !found.success && found.stderr.is_empty() {
        return Ok(None);
    }
    resolve_commit(repo, &reference).map(Some)
}

/// The refs under `prefix`, lowest number first.
fn saved_refs(repo: &Path, prefix: &str) -> Result<Vec<SavedRef>, String> {
    let listed = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)",
            prefix,
        ],
    )
    .map_err(CommandError::into_message)?;
    let mut found: Vec<SavedRef> = listed
        .lines()
        .filter_map(|line| {
            let (name, oid) = line.split_once('\0')?;
            let text = name.strip_prefix(prefix)?;
            let number: u32 = text.parse().ok()?;
            (number.to_string() == text).then(|| SavedRef {
                number,
                name: name.to_string(),
                oid: oid.trim().to_string(),
            })
        })
        .collect();
    found.sort_by_key(|saved| saved.number);
    Ok(found)
}

fn contains(repo: &Path, saved: &SavedRef, work: &Work) -> Result<bool, String> {
    if saved.oid == work.oid {
        return Ok(true);
    }
    if let Some((tree, parent)) = &work.made_from {
        let (saved_tree, saved_parent) = commit_tree_and_parent(repo, &saved.oid)?;
        return Ok(saved_tree == *tree && saved_parent.as_ref() == Some(parent));
    }
    let run = git_captured(
        repo,
        &["merge-base", "--is-ancestor", &work.oid, &saved.oid],
    )
    .map_err(CommandError::into_message)?;
    match run.status_code {
        0 => Ok(true),
        1 => Ok(false),
        code => Err(format!(
            "could not tell whether {} holds it already (git exit {code}): {}",
            saved.name,
            stderr_of(&run.stderr)
        )),
    }
}

/// Creates one ref. The one place where this module asks `gate`: it judges the
/// very arguments that run.
fn create_saved_ref(
    repo: &Path,
    reference: &str,
    oid: &str,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<(), String> {
    validate_ref_name(reference).map_err(CommandError::into_message)?;
    let argv = create_ref_argv(reference, oid);
    gate(&argv.args()).map_err(CommandError::into_message)?;
    let run = git_captured(repo, &argv.args()).map_err(CommandError::into_message)?;
    if run.success {
        return Ok(());
    }
    Err(format!(
        "{reference} could not be created: {}",
        stderr_of(&run.stderr)
    ))
}

/// Makes `work` reachable from a ref under `prefix`: one that holds it already,
/// or a new one with the next number. When another attempt takes that number
/// first, this looks again, and finds its own state there or goes one further.
fn keep(
    repo: &Path,
    prefix: &str,
    work: &Work,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<(), String> {
    let mut taken = String::new();
    for _ in 0..MAX_REF_ATTEMPTS {
        let saved = saved_refs(repo, prefix)?;
        for earlier in saved.iter().rev() {
            if contains(repo, earlier, work)? {
                return Ok(());
            }
        }
        let number = saved
            .last()
            .map_or(Some(1), |last| last.number.checked_add(1))
            .ok_or("there is no number left for another saved state")?;
        let reference = format!("{prefix}{number}");
        match create_saved_ref(repo, &reference, &work.oid, gate) {
            Ok(()) => return Ok(()),
            Err(why) => {
                if !saved_refs(repo, prefix)?.iter().any(|s| s.number == number) {
                    return Err(why);
                }
                taken = why;
            }
        }
    }
    Err(format!(
        "no free ref after {MAX_REF_ATTEMPTS} tries: {taken}"
    ))
}

fn named(files: &[&str]) -> String {
    let shown = files
        .iter()
        .take(NAMED_FILES)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    match files.len().saturating_sub(NAMED_FILES) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

/// The lane's changed files, once all of them can be saved.
fn files_to_save(lane: &Path, worktree_path: &str) -> Result<Vec<String>, String> {
    let (paths, truncated) =
        user_changed_paths(worktree_path).map_err(CommandError::into_message)?;
    if truncated {
        return Err(format!(
            "it has more than {} changed files, so the list was cut short",
            paths.len()
        ));
    }
    let mut files = Vec::with_capacity(paths.len());
    let (mut secrets, mut repositories, mut unreadable) = (Vec::new(), Vec::new(), Vec::new());
    let mut bytes: u64 = 0;
    for path in &paths {
        let full = lane.join(path);
        match std::fs::symlink_metadata(&full) {
            // A folder is listed itself when it is a repository of its own. Git
            // would record only which commit that is at, not what is in it.
            Ok(meta) if meta.is_dir() => {
                if path.ends_with('/') || full.join(".git").exists() {
                    repositories.push(path.as_str());
                }
                // Otherwise a folder took the place of a file. What is in it is
                // listed by name, and adding that takes the file out.
                continue;
            }
            Ok(meta) => {
                if secret_like_reason(path).is_some() {
                    secrets.push(path.as_str());
                }
                bytes = bytes.saturating_add(meta.len());
            }
            // Deleted: no content of it is copied.
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) => {}
            Err(_) => unreadable.push(path.as_str()),
        }
        files.push(path.clone());
    }
    let refused = [
        (&secrets, "these files look like credentials or secrets"),
        (&repositories, "these folders are repositories of their own"),
        (&unreadable, "these files cannot be read"),
    ]
    .iter()
    .filter(|(which, _)| !which.is_empty())
    .map(|(which, what)| format!("{what}: {}", named(which)))
    .collect::<Vec<_>>()
    .join("; ");
    if !refused.is_empty() {
        return Err(refused);
    }
    if bytes > MAX_SAVED_BYTES {
        return Err(format!(
            "its uncommitted files hold {bytes} bytes, over the limit of {MAX_SAVED_BYTES}"
        ));
    }
    Ok(files)
}

/// How many uncommitted files a saved commit says it holds. A commit the lane
/// made itself says nothing.
fn files_in(repo: &Path, oid: &str) -> Result<usize, String> {
    let text = git_text(repo, &["cat-file", "commit", oid]).map_err(CommandError::into_message)?;
    Ok(text
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(FILES_TRAILER))
        .and_then(|count| count.trim().parse().ok())
        .unwrap_or(0))
}

/// Saves everything `lane` holds and says where. `Ok` means the worktree and
/// the branch can go: whatever is not under a returned ref was in the race's
/// base commit, is ignored by Git, or is runtime state.
pub(crate) fn save_lane(
    repo: &Path,
    lane: &LaneToSave<'_>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<SavedLane, String> {
    let prefix = lane_prefix(lane.race_id, lane.candidate_id);
    let committed = |oid: String| Work {
        oid,
        made_from: None,
    };
    let gone = matches!(
        std::fs::symlink_metadata(lane.worktree_path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    );
    if !gone {
        let worktree = validate_repo(lane.worktree_path).map_err(CommandError::into_message)?;
        let head = resolve_commit(&worktree, "HEAD")?;
        let files = files_to_save(&worktree, lane.worktree_path)?;
        if !files.is_empty() {
            let message = format!(
                "Work of a retired race lane\n\nWaylode-Race: {}\nWaylode-Candidate: {}\n{FILES_TRAILER}{}\n",
                ref_part(lane.race_id),
                ref_part(lane.candidate_id),
                files.len()
            );
            let made = handoff::commit_named_paths(&worktree, &head, &files, &message)?;
            let work = Work {
                oid: made.work_oid,
                made_from: Some((made.tree_oid, head)),
            };
            keep(repo, &prefix, &work, gate)?;
        } else if head != lane.base_oid {
            keep(repo, &prefix, &committed(head), gate)?;
        }
    }
    if let Some(tip) = branch_tip(repo, lane.branch)?.filter(|tip| tip != lane.base_oid) {
        keep(repo, &prefix, &committed(tip), gate)?;
    }
    let mut saved = SavedLane::default();
    for state in saved_refs(repo, &prefix)? {
        saved.files = saved.files.max(files_in(repo, &state.oid)?);
        saved.refs.push(state.name);
    }
    Ok(saved)
}

#[cfg(test)]
#[path = "retired_lane_tests.rs"]
mod tests;
