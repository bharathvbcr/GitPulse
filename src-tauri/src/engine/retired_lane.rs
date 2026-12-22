// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Keeps the work of a Best-of-N lane before the lane is taken away.
//!
//! Promoting a winner or cancelling a race removes the other lanes' worktrees
//! and branches. [`save_lane`] first puts what a lane holds under
//! `refs/waylode/retired/<race>/<candidate>/<n>-<kind>`. The kind says what the
//! ref keeps:
//!
//! - `files`: a commit on top of the lane's `HEAD` with its uncommitted and
//!   untracked files as they are on the disk;
//! - `staged`: the same for what is staged, when a staged file differs from both
//!   the `HEAD` and the disk;
//! - `commits`: the lane's `HEAD` when there is neither of those, and the tip of
//!   its branch when no other ref contains it.
//!
//! The commits are made the way a handoff snapshot is
//! ([`handoff::tree_of_paths`]), so the lane's index, branch and files are not
//! touched, no `user.name` is needed and no commit hook runs. Files Git ignores
//! are not saved, and neither is the runtime state that
//! [`user_changed_paths_before_removal`] leaves out.
//!
//! Every state gets a number and a ref is only ever created, so a later attempt
//! never replaces an earlier one. Nothing in Waylode deletes or pushes these
//! refs; they stay until the person removes them.
//!
//! When anything stands in the way (a file that looks like a secret, a listing
//! that was cut short, a repository or submodule inside the lane, a merge or
//! rebase under way, a refused ref) nothing is assumed: the answer is an error
//! and the lane stays. [`save_and_remove_worktree`] and [`retire_lane`] look
//! again right before anything is deleted, and save what came in between.

use crate::engine::git_cli::{
    git, git_captured, git_captured_with_stdin, git_text, resolve_git_common_dir, validate_repo,
};
use crate::engine::git_writer::{deleted_branch_tip, validate_ref_name};
use crate::engine::handoff::{self, create_ref_argv, secret_like_reason, PathsToTake};
use crate::engine::process::{plain_path_text, BoundedRun};
use crate::engine::repo_op::parked_in;
use crate::engine::turn_checkpoint::commit_tree_and_parent;
use crate::engine::worktree::{
    files_set_aside, find_own_worktree_record, is_runtime_state_artifact_path,
    remove_worktree_after_look, remove_worktree_argv, still_listed,
    user_changed_paths_before_removal, WorktreeRemoval,
};
use crate::harness::GateArgv;
use crate::ipc_error::CommandError;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Asked about every Git command that changes the repository, with the very
/// arguments that run.
type Gate<'a> = &'a mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>;

/// The processes whose working directory is a folder or below it. `Err` when
/// the process table could not be read.
type WorkingIn<'a> = &'a dyn Fn(&Path) -> Result<Vec<i32>, String>;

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
/// How often a lane that keeps changing is saved again before it stays.
const MAX_ROUNDS: usize = 3;
/// How often a lane that a program works in is looked at again.
const IN_USE_POLL: Duration = Duration::from_millis(100);
/// Most files a lane is compared with itself by, ignored ones left out.
const MAX_LOOKED_AT: usize = 500_000;
const SECRETS: &str = "these files look like credentials or secrets";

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
    /// Commits an earlier attempt could not save after they lost their branch.
    /// The lane is not done before they are.
    pub unsaved: &'a [String],
}

impl LaneToSave<'_> {
    /// The folder of refs that belongs to this lane, with its closing slash.
    fn prefix(&self) -> String {
        lane_prefix(self.race_id, self.candidate_id)
    }
}

/// Where a lane's work is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SavedLane {
    /// Every ref that keeps a state of the lane, oldest first.
    pub refs: Vec<String>,
    /// Uncommitted and untracked files in the fullest of them, a renamed one
    /// once.
    pub files: usize,
}

/// What a ref keeps: the last part of its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Files,
    Staged,
    Commits,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Staged => "staged",
            Self::Commits => "commits",
        }
    }

    fn of(name: &str) -> Option<Self> {
        [Self::Files, Self::Staged, Self::Commits]
            .into_iter()
            .find(|kind| kind.name() == name)
    }

    fn subject(self) -> &'static str {
        match self {
            Self::Staged => "Staged work of a retired race lane",
            Self::Files | Self::Commits => "Work of a retired race lane",
        }
    }
}

struct SavedRef {
    number: u32,
    kind: Kind,
    name: String,
    oid: String,
}

/// A commit that has to be reachable before the lane goes.
struct Work {
    oid: String,
    kind: Kind,
    /// The tree and parent of a commit made here. An earlier attempt's commit
    /// with both the same holds the same files under another id.
    made_from: Option<(String, String)>,
}

impl Work {
    fn committed(oid: String) -> Self {
        Self {
            oid,
            kind: Kind::Commits,
            made_from: None,
        }
    }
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
            let (digits, kind) = text.split_once('-')?;
            let number: u32 = digits.parse().ok()?;
            let kind = Kind::of(kind)?;
            (number.to_string() == digits).then(|| SavedRef {
                number,
                kind,
                name: name.to_string(),
                oid: oid.trim().to_string(),
            })
        })
        .collect();
    found.sort_by_key(|saved| saved.number);
    Ok(found)
}

fn contains(repo: &Path, saved: &SavedRef, work: &Work) -> Result<bool, String> {
    if saved.oid == work.oid && work.made_from.is_none() {
        return Ok(true);
    }
    if let Some((tree, parent)) = &work.made_from {
        if saved.kind != work.kind {
            return Ok(false);
        }
        let (saved_tree, saved_parent) = commit_tree_and_parent(repo, &saved.oid)?;
        return Ok(saved_tree == *tree && saved_parent.as_ref() == Some(parent));
    }
    is_ancestor(repo, &work.oid, &saved.oid)
}

/// Creates one ref. The one place where this module asks `gate`: it judges the
/// very arguments that run.
fn create_saved_ref(repo: &Path, reference: &str, oid: &str, gate: Gate<'_>) -> Result<(), String> {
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
fn keep(repo: &Path, prefix: &str, work: &Work, gate: Gate<'_>) -> Result<(), String> {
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
        let reference = format!("{prefix}{number}-{}", work.kind.name());
        match create_saved_ref(repo, &reference, &work.oid, gate) {
            Ok(()) => return Ok(()),
            Err(why) => {
                if !saved_refs(repo, prefix)?
                    .iter()
                    .any(|s| s.name == reference)
                {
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

/// Whether the lane's directory is gone.
fn is_gone(lane: &LaneToSave<'_>) -> bool {
    matches!(
        std::fs::symlink_metadata(lane.worktree_path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    )
}

/// The lane's own folder in the repository's `worktrees`: its `HEAD`, index and
/// submodules. It outlives the lane's directory.
fn record_of(repo: &Path, lane: &LaneToSave<'_>) -> Result<Option<PathBuf>, String> {
    let common = resolve_git_common_dir(repo).map_err(CommandError::into_message)?;
    // Git removes the folder with the last linked worktree.
    match common.join("worktrees").try_exists() {
        Ok(true) => find_own_worktree_record(repo, &plain_path_text(lane.worktree_path))
            .map_err(CommandError::into_message),
        Ok(false) => Ok(None),
        Err(e) => Err(format!("its record could not be looked at: {e}")),
    }
}

/// The commit a lane is at, read from its record alone. `None` when that names a
/// branch that is not there, so there is no commit to save.
fn record_head(repo: &Path, record: &Path) -> Result<Option<String>, String> {
    let id = record
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("its record has no usable name")?;
    let why = match resolve_commit(repo, &format!("worktrees/{id}/HEAD")) {
        Ok(head) => return Ok(Some(head)),
        Err(why) => why,
    };
    let text = std::fs::read_to_string(record.join("HEAD"))
        .map_err(|e| format!("its HEAD could not be read: {e}"))?;
    if let Some(branch) = text.trim().strip_prefix("ref: refs/heads/") {
        if branch_tip(repo, branch)?.is_none() {
            return Ok(None);
        }
    }
    Err(why)
}

/// Whether the record holds repositories of submodules. Their commits are
/// nowhere else for sure, and go with the record.
fn has_submodule_repositories(record: &Path) -> Result<bool, String> {
    match std::fs::read_dir(record.join("modules")) {
        Ok(mut entries) => Ok(entries.next().is_some()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("its submodules could not be looked at: {e}")),
    }
}

/// Refuses a lane that holds something no saved commit can hold.
fn refuse_what_cannot_be_saved(record: &Path) -> Result<(), String> {
    if has_submodule_repositories(record)? {
        return Err(
            "it has submodules, and commits made in them would be lost with the lane. \
             Push or copy what you need from it, remove its worktree in the Worktrees panel, \
             and then cancel the race again"
                .into(),
        );
    }
    match parked_in(record) {
        Ok(None) => Ok(()),
        Ok(Some(operation)) => Err(format!(
            "a {operation} is under way in it; finish or abort that first"
        )),
        Err(e) => Err(format!(
            "Waylode could not tell whether a merge or rebase is under way in it: {e}"
        )),
    }
}

/// What the index alone knows and `git status` does not show.
#[derive(Default)]
struct IndexNotes {
    /// Paths of submodules.
    submodules: BTreeSet<String>,
    /// Entries Git was told not to compare, and that differ on the disk.
    hidden: Vec<String>,
}

/// Reads the index for submodules, which a setting can hide from `git status`,
/// and for entries marked assume-unchanged or skip-worktree, which it never
/// compares. One that is skipped and not on the disk is an ordinary sparse
/// checkout and no change.
fn index_notes(worktree: &Path) -> Result<IndexNotes, String> {
    let listed =
        git(worktree, &["ls-files", "-s", "-v", "-z"]).map_err(CommandError::into_message)?;
    let mut notes = IndexNotes::default();
    let mut compare: Vec<(String, String)> = Vec::new();
    for line in listed.split(|byte| *byte == 0).filter(|l| !l.is_empty()) {
        let unreadable = || "its index lists something Waylode cannot read".to_string();
        let tab = line
            .iter()
            .position(|b| *b == b'\t')
            .ok_or_else(unreadable)?;
        let about = std::str::from_utf8(&line[..tab]).map_err(|_| unreadable())?;
        let fields: Vec<&str> = about.split(' ').collect();
        let [tag, mode, oid, _stage] = fields.as_slice() else {
            return Err(unreadable());
        };
        let assumed = tag.starts_with(|c: char| c.is_ascii_lowercase());
        let skipped = tag.eq_ignore_ascii_case("s");
        let submodule = *mode == "160000";
        if !(assumed || skipped || submodule) {
            continue;
        }
        let path = std::str::from_utf8(&line[tab + 1..])
            .map_err(|_| "it has a marked file whose name is not text".to_string())?
            .to_string();
        if submodule {
            notes.submodules.insert(path);
            continue;
        }
        let meta = match std::fs::symlink_metadata(worktree.join(&path)) {
            Ok(meta) => meta,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                if !skipped {
                    notes.hidden.push(path);
                }
                continue;
            }
            Err(e) => return Err(format!("{path} cannot be read: {e}")),
        };
        // The list of names below has one per line, and a quote starts a quoted
        // one. Those, and anything that is not a plain file, count as changed.
        if !meta.is_file()
            || path.contains('\n')
            || path.starts_with('"')
            || is_executable(&meta).is_some_and(|on| on != (*mode == "100755"))
        {
            notes.hidden.push(path);
        } else {
            compare.push((path, (*oid).to_string()));
        }
    }
    if compare.is_empty() {
        return Ok(notes);
    }
    let names: String = compare
        .iter()
        .map(|(path, _)| format!("{path}\n"))
        .collect();
    let run = git_captured_with_stdin(
        worktree,
        &["hash-object", "--stdin-paths"],
        names.as_bytes(),
    )
    .map_err(CommandError::into_message)?;
    let hashed = String::from_utf8_lossy(&run.stdout);
    let on_disk: Vec<&str> = hashed.lines().collect();
    if !run.success || on_disk.len() != compare.len() {
        return Err(format!(
            "files marked unchanged could not be compared: {}",
            stderr_of(&run.stderr)
        ));
    }
    for ((path, oid), now) in compare.into_iter().zip(on_disk) {
        if oid != now {
            notes.hidden.push(path);
        }
    }
    Ok(notes)
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> Option<bool> {
    use std::os::unix::fs::PermissionsExt;
    Some(meta.permissions().mode() & 0o100 != 0)
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> Option<bool> {
    None
}

/// The lane's changed files, once all of them can be saved.
fn files_to_save(lane: &Path, worktree_path: &str, record: &Path) -> Result<PathsToTake, String> {
    let (paths, truncated) =
        user_changed_paths_before_removal(worktree_path).map_err(CommandError::into_message)?;
    if truncated {
        return Err(format!(
            "it has more than {} changed files, so the list was cut short",
            paths.len()
        ));
    }
    let notes = index_notes(lane)?;
    let mut take = PathsToTake {
        sparse: record.join("info").join("sparse-checkout").exists(),
        ..PathsToTake::default()
    };
    let (mut secrets, mut repositories, mut unreadable) = (Vec::new(), Vec::new(), Vec::new());
    // Git shows a submodule as changed only when its settings allow it, and
    // never shows files in the folder of one that is not set up.
    for path in &notes.submodules {
        match std::fs::read_dir(lane.join(path)) {
            Ok(mut entries) => {
                if entries.next().is_some() {
                    repositories.push(path.as_str());
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) => {}
            Err(_) => unreadable.push(path.as_str()),
        }
    }
    let mut bytes: u64 = 0;
    let all: BTreeSet<&String> = paths.iter().chain(&notes.hidden).collect();
    for path in all {
        let full = lane.join(path);
        match std::fs::symlink_metadata(&full) {
            Ok(meta) if meta.is_dir() => {
                if notes.submodules.contains(path) {
                    // Looked at above. Which commit it names is in the index.
                    continue;
                }
                // A folder is listed itself when it is a repository of its own.
                // Git would record only which commit that is at.
                if path.ends_with('/') || full.join(".git").exists() {
                    repositories.push(path.as_str());
                    continue;
                }
                // Otherwise a folder took the place of a file. What is in it is
                // listed by name.
                take.absent.push(path.clone());
            }
            Ok(meta) => {
                if secret_like_reason(path).is_some() {
                    secrets.push(path.as_str());
                }
                bytes = bytes.saturating_add(meta.len());
                take.present.push(path.clone());
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                take.absent.push(path.clone());
            }
            Err(_) => unreadable.push(path.as_str()),
        }
    }
    let refused = [
        (&secrets, SECRETS),
        (
            &repositories,
            "these folders are repositories of their own or submodules",
        ),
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
    Ok(take)
}

/// The paths that differ from `old` to `new`, with more options for the
/// comparison in `how`. A renamed file has both its names, or only the new one
/// with `-M`.
fn changed_names(repo: &Path, old: &str, new: &str, how: &[&str]) -> Result<Vec<String>, String> {
    let mut args = vec![
        "diff-tree",
        "-r",
        "-z",
        "--name-only",
        "--ignore-submodules=none",
    ];
    args.extend_from_slice(how);
    args.extend([old, new]);
    let listed = git(repo, &args).map_err(CommandError::into_message)?;
    Ok(listed
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect())
}

/// Whether something is staged that neither the lane's `HEAD` nor its files hold.
fn only_staged(repo: &Path, head: &str, disk: &str, staged: &str) -> Result<bool, String> {
    if staged == head || staged == disk {
        return Ok(false);
    }
    let not_in_head = changed_names(repo, head, staged, &["--no-renames"])?;
    let on_disk_otherwise: HashSet<String> = changed_names(repo, disk, staged, &["--no-renames"])?
        .into_iter()
        .collect();
    Ok(not_in_head
        .iter()
        .any(|name| on_disk_otherwise.contains(name) && !is_runtime_state_artifact_path(name)))
}

fn tree_of_commit(repo: &Path, commit: &str) -> Result<String, String> {
    git_text(
        repo,
        &["rev-parse", "--verify", &format!("{commit}^{{tree}}")],
    )
    .map(|out| out.trim().to_string())
    .map_err(CommandError::into_message)
}

/// The refs only this worktree has (`refs/worktree/`), from the record: each
/// file's name there and what it says.
fn own_ref_files(record: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let root = record.join("refs").join("worktree");
    let failed = |e: std::io::Error| format!("its own refs could not be read: {e}");
    let mut found = Vec::new();
    let mut folders = vec![root.clone()];
    while let Some(folder) = folders.pop() {
        let listing = match std::fs::read_dir(&folder) {
            Ok(listing) => listing,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(failed(e)),
        };
        for entry in listing {
            let path = entry.map_err(failed)?.path();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            let name = path.strip_prefix(&root).unwrap_or(&path);
            let text = std::fs::read(&path).map_err(failed)?;
            found.push((name.to_string_lossy().into_owned(), text));
        }
    }
    found.sort();
    Ok(found)
}

fn is_ancestor(repo: &Path, older: &str, newer: &str) -> Result<bool, String> {
    let run = git_captured(repo, &["merge-base", "--is-ancestor", older, newer])
        .map_err(CommandError::into_message)?;
    match run.status_code {
        0 => Ok(true),
        1 => Ok(false),
        code => Err(format!(
            "could not tell whether {newer} holds {older} (git exit {code}): {}",
            stderr_of(&run.stderr)
        )),
    }
}

/// The commits that only a ref of this worktree holds; those refs go with it.
fn commits_of_own_refs(at: &Path, head: &str, base: &str) -> Result<Vec<String>, String> {
    let listed = git_text(
        at,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objecttype)%00%(objectname)",
            "refs/worktree",
        ],
    )
    .map_err(CommandError::into_message)?;
    let mut commits = Vec::new();
    for line in listed.lines() {
        let fields: Vec<&str> = line.split('\0').collect();
        let [name, kind, oid] = fields.as_slice() else {
            return Err("its own refs could not be read".into());
        };
        if *kind != "commit" {
            return Err(format!(
                "its own ref {name} holds a {kind}, which cannot be saved; delete it if you do not need it"
            ));
        }
        if !is_ancestor(at, oid, head)? && !is_ancestor(at, oid, base)? {
            commits.push((*oid).to_string());
        }
    }
    Ok(commits)
}

/// The commits that hold everything the lane's directory and record hold. They
/// are written and not reachable yet.
fn collect(repo: &Path, lane: &LaneToSave<'_>) -> Result<Vec<Work>, String> {
    let Some(record) = record_of(repo, lane)? else {
        return if is_gone(lane) {
            Ok(Vec::new())
        } else {
            Err("Git has no record of this worktree".into())
        };
    };
    refuse_what_cannot_be_saved(&record)?;
    let gone = is_gone(lane);
    let (at, head) = if gone {
        // Git reads a worktree's own refs only from inside it.
        let own: Vec<String> = own_ref_files(&record)?.into_iter().map(|r| r.0).collect();
        if !own.is_empty() {
            return Err(format!(
                "its folder is gone, but its record {} still has refs of its own: {}",
                record.display(),
                named(&own.iter().map(String::as_str).collect::<Vec<_>>())
            ));
        }
        // The record still says where the lane was and what was staged.
        let head = record_head(repo, &record)?;
        (
            repo.to_path_buf(),
            head.unwrap_or_else(|| lane.base_oid.to_string()),
        )
    } else {
        let at = validate_repo(lane.worktree_path).map_err(CommandError::into_message)?;
        let head = resolve_commit(&at, "HEAD")?;
        (at, head)
    };
    let head_tree = tree_of_commit(repo, &head)?;
    let commit = |kind: Kind, tree: String| -> Result<Work, String> {
        let message = format!(
            "{}\n\nWaylode-Race: {}\nWaylode-Candidate: {}\n",
            kind.subject(),
            ref_part(lane.race_id),
            ref_part(lane.candidate_id),
        );
        let oid = handoff::commit_snapshot_tree(repo, &tree, &head, &message)?;
        Ok(Work {
            oid,
            kind,
            made_from: Some((tree, head.clone())),
        })
    };
    let mut works = Vec::new();
    let mut disk_tree = head_tree.clone();
    if !gone {
        let take = files_to_save(&at, lane.worktree_path, &record)?;
        if !(take.present.is_empty() && take.absent.is_empty()) {
            disk_tree = handoff::tree_of_paths(&at, &head, &take)?;
        }
        if disk_tree != head_tree {
            works.push(commit(Kind::Files, disk_tree.clone())?);
        }
    }
    let index = record.join("index");
    if index
        .try_exists()
        .map_err(|e| format!("its index could not be looked at: {e}"))?
    {
        let staged = handoff::tree_of_index(&at, &index)
            .map_err(|why| format!("what is staged in it could not be saved: {why}"))?;
        if only_staged(repo, &head_tree, &disk_tree, &staged)? {
            let names = changed_names(
                repo,
                &head_tree,
                &staged,
                &["--no-renames", "--diff-filter=d"],
            )?;
            let secrets: Vec<&str> = names
                .iter()
                .map(String::as_str)
                .filter(|name| secret_like_reason(name).is_some())
                .collect();
            if !secrets.is_empty() {
                return Err(format!("{SECRETS} and are staged: {}", named(&secrets)));
            }
            works.push(commit(Kind::Staged, staged)?);
        }
    }
    // Either of those has the lane's HEAD as its parent.
    let own = if gone {
        Vec::new()
    } else {
        commits_of_own_refs(&at, &head, lane.base_oid)?
    };
    if works.is_empty() && head != lane.base_oid {
        works.push(Work::committed(head));
    }
    works.extend(own.into_iter().map(Work::committed));
    Ok(works)
}

/// Every state of the lane that a ref keeps.
pub(crate) fn saved_lane(repo: &Path, lane: &LaneToSave<'_>) -> Result<SavedLane, String> {
    let mut saved = SavedLane::default();
    for state in saved_refs(repo, &lane.prefix())? {
        // Counted from the commit itself. Only Waylode makes these refs, so
        // the name says for sure which commits hold files.
        if state.kind == Kind::Files {
            let (tree, parent) = commit_tree_and_parent(repo, &state.oid)?;
            let parent = parent.ok_or_else(|| format!("{} has no parent", state.name))?;
            let files = changed_names(repo, &parent, &tree, &["-M"])?.len();
            saved.files = saved.files.max(files);
        }
        saved.refs.push(state.name);
    }
    Ok(saved)
}

/// Makes the commit the lane's branch is at reachable from a ref, and returns
/// it. `None` when there is no such branch.
pub(crate) fn save_branch_tip(
    repo: &Path,
    lane: &LaneToSave<'_>,
    gate: Gate<'_>,
) -> Result<Option<String>, String> {
    let tip = branch_tip(repo, lane.branch)?;
    if let Some(tip) = tip.as_ref().filter(|tip| *tip != lane.base_oid) {
        keep(repo, &lane.prefix(), &Work::committed(tip.clone()), gate)?;
    }
    Ok(tip)
}

/// Makes sure that the commit a branch was deleted at is saved. `checked` is
/// what [`save_branch_tip`] saw just before, `deleted` what Git says it deleted:
/// another one means a commit was made in between. No ref holds that one now, and
/// it is saved while its objects are still there. If that fails, `unsaved` gets
/// the commit, for the next attempt.
pub(crate) fn save_deleted_tip(
    repo: &Path,
    lane: &LaneToSave<'_>,
    checked: &str,
    deleted: Option<String>,
    unsaved: &mut Option<String>,
    gate: Gate<'_>,
) -> Result<(), String> {
    let Some(deleted) = deleted else {
        return Err(format!(
            "branch {} was deleted, but Git did not say at which commit. It was at {checked} just before, which is saved",
            lane.branch
        ));
    };
    if deleted == checked || deleted == lane.base_oid {
        return Ok(());
    }
    keep(repo, &lane.prefix(), &Work::committed(deleted.clone()), gate).map_err(|why| {
        *unsaved = Some(deleted.clone());
        format!(
            "branch {branch} was deleted at a commit made just before, and that could not be saved: {why}. To get it back, run: git branch {branch} {deleted}",
            branch = lane.branch
        )
    })
}

/// Saves everything `lane` holds and says where. `Ok` means that at some moment
/// during this call all of it was under a returned ref, except what was in the
/// race's base commit, is ignored by Git, or is runtime state. Whether that is
/// still so is for [`LaneLook`] to say.
pub(crate) fn save_lane(
    repo: &Path,
    lane: &LaneToSave<'_>,
    gate: Gate<'_>,
) -> Result<SavedLane, String> {
    for work in collect(repo, lane)? {
        keep(repo, &lane.prefix(), &work, gate)?;
    }
    save_branch_tip(repo, lane, gate)?;
    for oid in lane.unsaved {
        let commit = resolve_commit(repo, oid)
            .map_err(|why| format!("commit {oid}, which lost its branch, is not there: {why}"))?;
        keep(repo, &lane.prefix(), &Work::committed(commit), gate)?;
    }
    saved_lane(repo, lane)
}

/// Tells whether a lane changed, from the disk alone. Once the lane was moved
/// aside for its removal Git cannot be run in it, and this looks under the
/// repository's lock, so it reads no file but the lane's `HEAD` and index.
struct LaneLook {
    record: Option<PathBuf>,
    /// Files and folders Git ignores, when this was made. They are not saved, so
    /// they may change.
    ignored: HashSet<PathBuf>,
}

impl LaneLook {
    fn new(repo: &Path, lane: &LaneToSave<'_>) -> Result<Self, String> {
        let mut look = Self {
            record: record_of(repo, lane)?,
            ignored: HashSet::new(),
        };
        if look.record.is_none() || is_gone(lane) {
            return Ok(look);
        }
        let at = validate_repo(lane.worktree_path).map_err(CommandError::into_message)?;
        let listed = git(
            &at,
            &[
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory",
                "-z",
            ],
        )
        .map_err(CommandError::into_message)?;
        // A folder is listed too when only what is in it now is ignored. A new
        // file there would count, so only folders that are ignored themselves
        // are left out.
        let mut folders = Vec::new();
        for name in listed.split(|byte| *byte == 0).filter(|n| !n.is_empty()) {
            if name.ends_with(b"/") {
                folders.extend_from_slice(name);
                folders.push(0);
            } else {
                look.ignored.extend(path_from_git(name));
            }
        }
        if !folders.is_empty() {
            let run = git_captured_with_stdin(&at, &["check-ignore", "-z", "--stdin"], &folders)
                .map_err(CommandError::into_message)?;
            // 1 means that none of them is.
            if !matches!(run.status_code, 0 | 1) || run.incomplete.is_some() {
                return Err(format!(
                    "its ignored folders could not be listed: {}",
                    stderr_of(&run.stderr)
                ));
            }
            for name in run.stdout.split(|byte| *byte == 0) {
                look.ignored
                    .extend(path_from_git(name.strip_suffix(b"/").unwrap_or(name)));
            }
        }
        Ok(look)
    }

    /// A digest of all that would be saved: where `HEAD` is, the index, and
    /// for each file under `root` its name, size, times and attributes, and on
    /// Unix its identity. Writing to a file changes one of those.
    fn state(&self, repo: &Path, root: &Path) -> Result<[u8; 32], String> {
        let mut digest = Sha256::new();
        let mut add = |bytes: &[u8]| {
            digest.update((bytes.len() as u64).to_le_bytes());
            digest.update(bytes);
        };
        if let Some(record) = &self.record {
            refuse_what_cannot_be_saved(record)?;
            add(record_head(repo, record)?.unwrap_or_default().as_bytes());
            for (name, text) in own_ref_files(record)? {
                add(name.as_bytes());
                add(&text);
            }
            for name in ["HEAD", "index"] {
                match std::fs::read(record.join(name)) {
                    Ok(bytes) => add(&bytes),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => add(b"none"),
                    Err(e) => return Err(format!("its {name} could not be read: {e}")),
                }
            }
        }
        let vanished = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
        let failed = |at: &Path, e: std::io::Error| format!("{} cannot be read: {e}", at.display());
        let mut folders = vec![PathBuf::new()];
        let mut looked_at = 0_usize;
        while let Some(folder) = folders.pop() {
            let at = root.join(&folder);
            let listing = match std::fs::read_dir(&at) {
                Ok(listing) => listing,
                Err(e) if vanished(&e) => continue,
                Err(e) => return Err(failed(&at, e)),
            };
            let mut names = Vec::new();
            for entry in listing {
                names.push(entry.map_err(|e| failed(&at, e))?.file_name());
            }
            names.sort();
            for name in names {
                let path = folder.join(&name);
                if self.ignored.contains(&path)
                    || is_runtime_state_artifact_path(&path.to_string_lossy().replace('\\', "/"))
                {
                    continue;
                }
                looked_at += 1;
                if looked_at > MAX_LOOKED_AT {
                    return Err(format!("it has more than {MAX_LOOKED_AT} files to check"));
                }
                let meta = match std::fs::symlink_metadata(root.join(&path)) {
                    Ok(meta) => meta,
                    Err(e) if vanished(&e) => continue,
                    Err(e) => return Err(failed(&root.join(&path), e)),
                };
                if meta.is_dir() {
                    folders.push(path);
                    continue;
                }
                add(path.as_os_str().as_encoded_bytes());
                add(format!(
                    "{:?} {} {:?}",
                    meta.file_type(),
                    meta.len(),
                    meta.modified()
                )
                .as_bytes());
                // Its creation time comes with the rest. The file's id would
                // take opening every file.
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    add(format!("{} {}", meta.creation_time(), meta.file_attributes()).as_bytes());
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    add(format!(
                        "{} {} {} {}",
                        meta.ino(),
                        meta.mode(),
                        meta.ctime(),
                        meta.ctime_nsec()
                    )
                    .as_bytes());
                }
            }
        }
        Ok(digest.finalize().into())
    }
}

#[cfg(unix)]
fn path_from_git(name: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    (!name.is_empty()).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(name)))
}

#[cfg(not(unix))]
fn path_from_git(name: &[u8]) -> Option<PathBuf> {
    std::str::from_utf8(name)
        .ok()
        .filter(|name| !name.is_empty())
        .map(PathBuf::from)
}

/// Saves the lane and removes its worktree, unless something in it changes in
/// between: the removal looks once more when nothing but a rename has happened,
/// and a lane that changed or that a program works in is put back and tried
/// again, up to [`MAX_ROUNDS`] times. Before each round this waits for such
/// programs to end, for as long as `wait` lasts; what it waited is taken off
/// `wait`, so that several lanes can share it. They may be the app's own: it runs
/// Git in a lane when an agent ends, and that can write as well. A lane that a
/// program goes on working in stays. `Ok` carries what is left to say
/// about files that could not be deleted. `Err` means the worktree is still
/// there, or says where its files are.
pub(crate) fn save_and_remove_worktree(
    repo_path: &str,
    repo: &Path,
    lane: &LaneToSave<'_>,
    force: bool,
    wait: &mut Duration,
    gate: Gate<'_>,
) -> Result<WorktreeRemoval, String> {
    save_and_remove_worktree_with(
        repo_path,
        repo,
        lane,
        force,
        wait,
        gate,
        &crate::sysload::procscan::working_in,
    )
}

/// Refuses while a process has its working directory at `at` or below, by what
/// `working_in` finds. It is asked with the path the system knows the folder by.
fn refuse_in_use(at: &Path, working_in: WorkingIn<'_>) -> Result<(), String> {
    let at = match std::fs::canonicalize(at) {
        Ok(at) => at,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("This lane stays, because it cannot be read: {e}")),
    };
    let pids = working_in(&at).map_err(|why| {
        format!(
            "This lane stays, because Waylode could not tell whether a program is still running in its worktree: {why}"
        )
    })?;
    if pids.is_empty() {
        return Ok(());
    }
    Err(format!(
        "This lane stays, because a program is still running in its worktree ({})",
        crate::terminal::foreground::describe_pids(&pids)
    ))
}

/// Waits until nothing works in `at` ([`refuse_in_use`]), at most for `wait`,
/// which it takes the time off. Looks at least once.
fn wait_until_free(
    at: &Path,
    working_in: WorkingIn<'_>,
    wait: &mut Duration,
) -> Result<(), String> {
    loop {
        let began = Instant::now();
        let Err(why) = refuse_in_use(at, working_in) else {
            return Ok(());
        };
        if wait.is_zero() {
            return Err(why);
        }
        std::thread::sleep(IN_USE_POLL.min(*wait));
        *wait = wait.saturating_sub(began.elapsed());
    }
}

/// Refuses while files of the lane are set aside: what is at its path, if
/// anything, is not the lane then.
fn refuse_set_aside(repo: &Path, lane: &LaneToSave<'_>) -> Result<(), String> {
    match files_set_aside(repo, &plain_path_text(lane.worktree_path)) {
        Ok(None) => Ok(()),
        Ok(Some(aside)) => Err(format!(
            "This lane stays, because its files could not be put back at {}: {}. They are in {}. \
             Cancel the race again when that is out of the way",
            lane.worktree_path,
            aside.why,
            aside.at.display()
        )),
        Err(e) => Err(format!("This lane stays, because {}", e.message())),
    }
}

fn save_and_remove_worktree_with(
    repo_path: &str,
    repo: &Path,
    lane: &LaneToSave<'_>,
    force: bool,
    wait: &mut Duration,
    gate: Gate<'_>,
    working_in: WorkingIn<'_>,
) -> Result<WorktreeRemoval, String> {
    let not_saved =
        |why: String| format!("This lane stays, because its work could not be saved: {why}");
    // Why the last round has to be repeated.
    let mut again = String::new();
    for _ in 0..MAX_ROUNDS {
        refuse_set_aside(repo, lane)?;
        wait_until_free(Path::new(lane.worktree_path), working_in, wait)?;
        // Looked at before it is saved, so that a change during the save counts.
        let look = LaneLook::new(repo, lane).map_err(not_saved)?;
        let before = look
            .state(repo, Path::new(lane.worktree_path))
            .map_err(not_saved)?;
        save_lane(repo, lane, gate).map_err(not_saved)?;
        if is_gone(lane)
            && !still_listed(repo, lane.worktree_path).map_err(CommandError::into_message)?
        {
            return Ok(WorktreeRemoval::default());
        }
        gate(&remove_worktree_argv(lane.worktree_path, force).args())
            .map_err(CommandError::into_message)?;
        again.clear();
        let removed = remove_worktree_after_look(repo_path, lane.worktree_path, force, &mut |at| {
            // No waiting here: the repository is locked.
            if let Err(why) = refuse_in_use(at, working_in) {
                again.clone_from(&why);
                return Err(CommandError::plain(why));
            }
            match look.state(repo, at) {
                Ok(now) if now == before => Ok(()),
                Ok(_) => {
                    again = not_saved(format!(
                        "something kept changing it, also after {MAX_ROUNDS} tries"
                    ));
                    Err(CommandError::plain("it changed after it was saved"))
                }
                Err(why) => Err(CommandError::plain(not_saved(why))),
            }
        });
        let why = match removed {
            Ok(removal) => return Ok(removal),
            Err(e) => e.into_message(),
        };
        // Not put back: nothing may be made of what is at the path now.
        refuse_set_aside(repo, lane)?;
        if again.is_empty() || is_gone(lane) {
            return Err(why);
        }
    }
    Err(again)
}

/// Deletes the lane's branch, with its tip saved right before and compared with
/// what Git says it deleted. `run` runs Git with the arguments `gate` judged.
fn delete_lane_branch(
    repo: &Path,
    lane: &LaneToSave<'_>,
    unsaved: &mut Option<String>,
    gate: Gate<'_>,
    run: &mut dyn FnMut(&[&str]) -> Result<BoundedRun, CommandError>,
) -> Result<(), String> {
    if branch_tip(repo, lane.branch)?.is_none() {
        return Ok(());
    }
    let delete = ["branch", "-D", lane.branch];
    gate(&GateArgv::plain_args(&delete)).map_err(CommandError::into_message)?;
    let Some(tip) = save_branch_tip(repo, lane, gate).map_err(|why| {
        format!(
            "Branch {} stays, because it could not be saved: {why}",
            lane.branch
        )
    })?
    else {
        return Ok(());
    };
    let done = run(&delete).map_err(CommandError::into_message)?;
    if !done.success {
        let why = stderr_of(&done.stderr);
        return Err(if why.is_empty() {
            format!("git branch -D {} failed", lane.branch)
        } else {
            why
        });
    }
    let deleted = deleted_branch_tip(repo, &String::from_utf8_lossy(&done.stdout));
    save_deleted_tip(repo, lane, &tip, deleted, unsaved, gate)
}

/// What became of a lane.
#[derive(Debug, Default)]
pub(crate) struct RetiredLane {
    pub worktree_removed: bool,
    /// The branch is gone and every commit it had is saved.
    pub branch_deleted: bool,
    pub saved: SavedLane,
    /// A commit that lost its branch and could not be saved.
    pub unsaved: Option<String>,
    pub errors: Vec<String>,
}

/// Saves a lane, removes its worktree and then deletes its branch, each through
/// `gate`. A lane whose work cannot be saved keeps both. A worktree or branch
/// that is already gone counts as removed, so retrying finishes a lane whose
/// earlier teardown stopped part-way. The branch is left while its worktree is
/// still there, since Git refuses to delete a checked-out branch. For `wait` see
/// [`save_and_remove_worktree`].
pub(crate) fn retire_lane(
    repo_path: &str,
    lane: &LaneToSave<'_>,
    wait: &mut Duration,
    gate: Gate<'_>,
) -> RetiredLane {
    let mut retired = RetiredLane::default();
    let repo = match validate_repo(repo_path) {
        Ok(repo) => repo,
        Err(e) => {
            retired.errors.push(e.into_message());
            return retired;
        }
    };
    match save_and_remove_worktree(repo_path, &repo, lane, true, wait, gate) {
        Ok(left) => {
            retired.worktree_removed = true;
            retired.errors.extend(left.cleanup_error);
            retired.errors.extend(left.sweep_problems);
            let unsaved = &mut retired.unsaved;
            match delete_lane_branch(&repo, lane, unsaved, gate, &mut |argv| {
                git_captured(&repo, argv)
            }) {
                Ok(()) => retired.branch_deleted = true,
                Err(why) => retired.errors.push(why),
            }
        }
        Err(why) => retired.errors.push(why),
    }
    // Also after an error: some of it may be saved.
    match saved_lane(&repo, lane) {
        Ok(saved) => retired.saved = saved,
        Err(why) => retired.errors.push(format!(
            "the saved work under {} could not be listed: {why}",
            lane.prefix()
        )),
    }
    retired
}

#[cfg(test)]
#[path = "retired_lane_tests.rs"]
mod tests;
