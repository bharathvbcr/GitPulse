// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The stash stack: listing it, and applying/popping/dropping entries safely.
//!
//! Before this module the client could only `stash push` and `stash pop`, and
//! `pop` always took entry 0 sight-unseen. That is the wrong shape for a GUI,
//! for two reasons that are the same reason:
//!
//! * **The stack is shared and it moves.** Every worktree of a repository, and
//!   every other client or agent touching it, pushes onto one stack. An index
//!   the user saw thirty seconds ago can now name someone else's work.
//! * **`pop` and `drop` are destructive and index-addressed.** `git stash drop`
//!   refuses an object id — it only takes `stash@{n}` — so an index that has
//!   shifted silently destroys the wrong entry.
//!
//! Every mutating call therefore carries the object id the caller *believed*
//! that index held. Under the repository mutation lock this module re-resolves
//! the index and refuses when the two disagree, so a stale UI can fail loudly
//! but can never discard work the user never looked at. `apply` accepts an
//! object id directly (git allows it there), so it addresses the exact commit
//! and needs no index at all.

use crate::engine::git_cli::{
    git_captured, git_captured_with_stdin, git_preflight, git_text, git_text_once_with_config,
    git_with_index, is_transient_git_lock_error, parse_git_version, resolve_git_dir, validate_repo,
    GitPreflight, STASH_STAGED,
};
use crate::engine::git_reader::{
    parse_numstat_files, symbolic_ref_target, CompareFiles, DiffPayload, GitReader, PatchSource,
};
use crate::engine::git_writer::{
    config_get_exact, repo_mutation_lock, validate_oid, validate_short_ref_name,
    worktree_mutation_lock, GitWriter,
};
use crate::engine::index_notes::index_notes;
use crate::engine::lane_hooks::known_not_to_take_code;
use crate::engine::lane_hooks::plain_words;
use crate::engine::turn_checkpoint::{TempIndex, STAGING_FLAGS};
use crate::harness::host_command::Allowed;
use crate::harness::{GateArgv, HostCommand};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};

/// The closing sentence of both stale-stack refusals.
pub(crate) const STALE_STACK_HINT: &str = "Refresh the stash list and try again.";

/// A stale-stack refusal, typed where it is written (see `crate::ipc_error`):
/// the panel refreshes on the `StaleStash` kind and never reads the sentence.
pub(super) fn stale(message: String) -> CommandError {
    CommandError::typed(crate::ipc_error::IpcErrorKind::StaleStash, message)
}

/// Upper bound on entries returned in one listing. A stash stack this deep is
/// already pathological; the bound keeps a runaway `.git` from pulling an
/// unbounded payload through the IPC boundary.
pub(super) const MAX_STASH_ENTRIES: usize = 500;
const MAX_STASH_LIST_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StashList {
    pub entries: Vec<StashEntry>,
    /// More entries exist, or a byte/record limit prevented a complete read.
    pub truncated: bool,
}

/// One entry on the stash stack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StashEntry {
    /// Position on the stack right now. Valid only until the stack moves,
    /// which is exactly why `oid` travels beside it.
    pub index: usize,
    /// `stash@{n}` — the only spelling `pop` and `drop` accept.
    pub selector: String,
    /// The stash commit. Stable identity, and the guard against a stale index.
    pub oid: String,
    /// Git's own subject line, e.g. `On main: refactor the parser`.
    pub subject: String,
    /// The user's message with git's `On <branch>: ` / `WIP on <branch>: `
    /// prefix removed, or the whole subject when it carries no prefix.
    pub message: String,
    /// Branch the stash was taken on, when the subject records one.
    pub branch: Option<String>,
    /// Author timestamp, seconds since the epoch.
    pub timestamp: i64,
}

/// What to do with an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StashAction {
    /// Restore the entry's changes and leave it on the stack.
    Apply,
    /// Restore the entry's changes and remove it from the stack.
    Pop,
    /// Remove the entry without restoring anything. Destructive.
    Drop,
    /// Check out a new branch at the commit the entry was made on, restore the
    /// entry there and remove it. For an entry that no longer applies here.
    Branch,
}

impl StashAction {
    pub fn label(self) -> &'static str {
        match self {
            StashAction::Apply => "apply",
            StashAction::Pop => "pop",
            StashAction::Drop => "drop",
            StashAction::Branch => "branch",
        }
    }
}

/// What an action takes besides the entry. The default is what plain
/// `git stash <action>` does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StashActionOptions {
    /// `--index` for `Apply` and `Pop`: staged changes come back staged. `Branch`
    /// always does this, and `Drop` restores nothing.
    pub restore_index: bool,
    /// The branch `Branch` makes. Nothing else reads it.
    pub branch_name: Option<String>,
}

/// Splits git's stash subject into its branch and the human message.
///
/// Git writes `WIP on <branch>: <sha> <subject>` for an automatic message and
/// `On <branch>: <message>` for an explicit one. Anything else is a message in
/// its own right and is returned whole — inventing a branch from an
/// unrecognized shape would attribute a stash to the wrong branch.
fn split_subject(subject: &str) -> (Option<String>, String) {
    for prefix in ["WIP on ", "On "] {
        if let Some(rest) = subject.strip_prefix(prefix) {
            if let Some((branch, message)) = rest.split_once(": ") {
                let branch = branch.trim();
                if !branch.is_empty() {
                    return (Some(branch.to_string()), message.trim().to_string());
                }
            }
        }
    }
    (None, subject.trim().to_string())
}

/// Parses the NUL-separated `stash list` stream into entries.
///
/// The format emits four fields per record and `-z` separates records with NUL
/// as well, so the stream is a flat run of 4-tuples. A trailing partial group
/// (a truncated read) is dropped rather than filled with defaults: half an
/// entry addressed by index is precisely the hazard this module exists to
/// prevent.
fn parse_stash_list(raw: &str) -> StashList {
    let fields: Vec<&str> = raw.split('\0').collect();
    let mut entries = Vec::new();
    let (groups, remainder) = fields.as_chunks::<4>();
    let mut truncated = groups.len() > MAX_STASH_ENTRIES || remainder.iter().any(|s| !s.is_empty());
    for (position, group) in groups.iter().enumerate() {
        if entries.len() >= MAX_STASH_ENTRIES {
            break;
        }
        let (selector, oid, timestamp, subject) = (group[0], group[1], group[2], group[3]);
        let selector = selector.trim();
        let oid = oid.trim();
        if selector.is_empty() || oid.is_empty() {
            truncated = true;
            continue;
        }
        if selector != format!("stash@{{{position}}}") || validate_oid(oid).is_err() {
            truncated = true;
            continue;
        }
        let (branch, message) = split_subject(subject);
        entries.push(StashEntry {
            // Git lists newest first and `stash@{n}` counts the same way, so
            // the position in this stream IS the index. Parsing it out of the
            // selector instead would trust a string git already told us.
            index: position,
            selector: selector.to_string(),
            oid: oid.to_string(),
            subject: subject.trim().to_string(),
            message,
            branch,
            timestamp: timestamp.trim().parse::<i64>().unwrap_or(0),
        });
    }
    StashList { entries, truncated }
}

/// Recorded reason a `stash::apply_oid_with_gate` call did not leave the target
/// worktree with the applied changes.
#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub enum StashApplyError {
    /// Applying the stash commit conflicted (or failed), and the target
    /// worktree was reset and cleaned back to an empty porcelain status.
    Conflict(String),
    /// Applying the stash commit failed AND resetting/cleaning the target
    /// worktree failed or left non-empty porcelain status.
    RollbackFailed(String),
    /// Validation, parked-repo refusal, or gate refusal before applying.
    Git(CommandError),
}

impl std::fmt::Display for StashApplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict(msg) | Self::RollbackFailed(msg) => f.write_str(msg),
            Self::Git(err) => f.write_str(err.message()),
        }
    }
}

impl std::error::Error for StashApplyError {}

impl From<CommandError> for StashApplyError {
    fn from(err: CommandError) -> Self {
        Self::Git(err)
    }
}

impl From<StashApplyError> for CommandError {
    fn from(err: StashApplyError) -> Self {
        match err {
            StashApplyError::Git(e) => e,
            other => CommandError::from(other.to_string()),
        }
    }
}

/// Lists the stash stack, newest first.
pub fn list(repo_path: &str) -> Result<StashList, CommandError> {
    let repo = validate_repo(repo_path)?;
    list_in(&repo)
}

/// Why a `git stash push` did not succeed, and whether it had saved anything.
#[derive(Debug)]
pub(crate) enum PushError {
    /// Refused before Git ran: see [`changed_places`].
    Refused(CommandError),
    /// No entry was made.
    NothingSaved(CommandError),
    /// Git made an entry and then failed; the message says where the work is.
    Saved(CommandError),
}

/// The commit `refs/stash` points at, if there is one.
pub(crate) fn tip(repo: &Path) -> Result<Option<String>, CommandError> {
    let run = git_captured(repo, &["rev-parse", "-q", "--verify", "refs/stash"])?;
    match run.status_code {
        0 => Ok(Some(
            String::from_utf8_lossy(&run.stdout).trim().to_string(),
        )),
        1 => Ok(None),
        code => Err(format!(
            "Git couldn't read the stash list (exit {code}): {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into()),
    }
}

/// What a kept autostash is called on the stash list.
pub(crate) const AUTOSTASH_ENTRY: &str = "Autostash kept by Waylode";

/// Git puts autostashed changes back only when its merge or rebase ends, after
/// the hooks that run on the way. A command that failed, was cancelled or ran
/// out of time can leave them in a marker file and nowhere else: not in the
/// stash list, and the working tree reads clean. This looks for them after such
/// a command and puts where they are in front of `error`, so that a screen
/// which cuts a long message still shows it.
///
/// With no merge or rebase under way they are put on the stash list and the
/// marker is removed, in that order. Otherwise, or when anything fails, the
/// marker stays. Nothing is applied. No lock keeps another checkout from the
/// stash list they share, so the entry need not be the newest one.
pub(crate) fn keep_autostash(repo: &Path, error: CommandError) -> CommandError {
    match autostash_note(repo) {
        Some(note) => error.map_message(|message| format!("{note}\n\n{message}")),
        None => error,
    }
}

/// [`keep_autostash`] for a caller that puts the sentences somewhere else than
/// in front of an error. `None` when there is no autostash to speak of.
pub(crate) fn autostash_note(repo: &Path) -> Option<String> {
    // The request may be the thing that was cancelled; this must still run.
    let _own = crate::engine::process::read_cancel::enter(None);
    let notes = autostash_left(repo);
    (!notes.is_empty()).then(|| notes.join(" "))
}

/// One sentence or two for every autostash found, after keeping those that no
/// unfinished operation owns. A check that could not run says so.
fn autostash_left(repo: &Path) -> Vec<String> {
    let unchecked = |why: &str| {
        format!(
            "Waylode could not check whether your uncommitted changes were left in an \
             autostash ({why}). Look in `git stash list` and for MERGE_AUTOSTASH before \
             going on."
        )
    };
    let git_dir = match resolve_git_dir(repo) {
        Ok(dir) => dir,
        Err(e) => return vec![unchecked(e.message())],
    };
    // A rebase stopped before it began leaves its directory with only the
    // autostash in it and HEAD still on the branch. Anything more, or a
    // detached HEAD, is one that is under way.
    // Both can be true at once: a rebase that replays a merge stops with
    // MERGE_HEAD inside the rebase.
    let under_way = || -> Result<UnderWay, CommandError> {
        let io = |e: std::io::Error| CommandError::plain(e.to_string());
        let mut found = UnderWay {
            merge: git_dir.join("MERGE_HEAD").try_exists().map_err(io)?,
            rebase: false,
        };
        for dir in ["rebase-merge", "rebase-apply"] {
            let entries = match std::fs::read_dir(git_dir.join(dir)) {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(io(e)),
            };
            for entry in entries {
                found.rebase |= entry.map_err(io)?.file_name() != "autostash";
            }
            found.rebase |= git_captured(repo, &["symbolic-ref", "-q", "HEAD"])?.status_code != 0;
        }
        Ok(found)
    };
    let under_way = match under_way() {
        Ok(found) => found,
        Err(e) => return vec![unchecked(e.message())],
    };
    let mut notes = Vec::new();

    match merge_autostash(repo, &git_dir) {
        Ok(Some(oid)) => {
            let held = match under_way {
                UnderWay {
                    merge: false,
                    rebase: false,
                } => None,
                // `git merge --quit` would also delete the MERGE_HEAD the
                // rebase is stopped on, so no command is named here.
                UnderWay { rebase: true, .. } => Some(Held {
                    by: "rebase",
                    quit: false,
                }),
                UnderWay { rebase: false, .. } => Some(Held {
                    by: "merge",
                    quit: true,
                }),
            };
            let remove =
                || git_text(repo, &["update-ref", "-d", "MERGE_AUTOSTASH", &oid]).map(drop);
            let gone = || matches!(merge_autostash(repo, &git_dir), Ok(None));
            notes.push(keep_one(
                repo,
                &git_dir,
                held,
                &oid,
                "MERGE_AUTOSTASH",
                remove,
                gone,
            ));
        }
        Ok(None) => {}
        Err(e) => notes.push(unchecked(e.message())),
    }

    for dir in ["rebase-merge", "rebase-apply"] {
        let marker = git_dir.join(dir).join("autostash");
        let oid = match recorded_commit(&marker) {
            Ok(Some(oid)) => oid,
            Ok(None) => continue,
            Err(e) => {
                notes.push(unchecked(e.message()));
                continue;
            }
        };
        let held = (under_way.merge || under_way.rebase).then_some(Held {
            by: "rebase",
            quit: under_way.rebase,
        });
        let name = format!("{dir}/autostash");
        let remove = || {
            std::fs::remove_file(&marker).map_err(|e| CommandError::plain(e.to_string()))?;
            // Left empty, the directory would refuse the next rebase. Anything
            // else in it keeps it.
            if let Err(e) = std::fs::remove_dir(git_dir.join(dir)) {
                log::warn!(target: "stash", "{dir} was left in place: {e}");
            }
            Ok(())
        };
        let gone = || matches!(marker.try_exists(), Ok(false));
        notes.push(keep_one(repo, &git_dir, held, &oid, &name, remove, gone));
    }
    notes
}

/// What is unfinished in a checkout.
#[derive(Clone, Copy)]
struct UnderWay {
    merge: bool,
    rebase: bool,
}

/// The unfinished operation an autostash is left with, and whether its
/// `--quit` is safe to name.
struct Held {
    by: &'static str,
    quit: bool,
}

/// The commit id an autostash file holds, `None` without the file.
fn recorded_commit(file: &Path) -> Result<Option<String>, CommandError> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(CommandError::plain(e.to_string())),
    };
    let oid = text.trim();
    if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(CommandError::plain(format!(
            "{} does not hold a commit id",
            file.display()
        )));
    }
    Ok(Some(oid.to_string()))
}

/// The commit MERGE_AUTOSTASH names. The file is read first: Git before 2.45
/// refuses `show-ref --verify` for a name outside `refs/`. Git is asked only
/// without the file, where reftable keeps the ref; `rev-parse` would answer
/// with a branch of that name.
fn merge_autostash(repo: &Path, git_dir: &Path) -> Result<Option<String>, CommandError> {
    if let Some(oid) = recorded_commit(&git_dir.join("MERGE_AUTOSTASH"))? {
        return Ok(Some(oid));
    }
    let run = git_captured(repo, &["show-ref", "--verify", "--hash", "MERGE_AUTOSTASH"])?;
    Ok((run.status_code == 0).then(|| String::from_utf8_lossy(&run.stdout).trim().to_string()))
}

/// Keeps the autostash `oid` that `marker` holds, and says what became of it.
/// `gone` says whether the marker is known to be absent.
fn keep_one(
    repo: &Path,
    git_dir: &Path,
    held: Option<Held>,
    oid: &str,
    marker: &str,
    remove: impl FnOnce() -> Result<(), CommandError>,
    gone: impl Fn() -> bool,
) -> String {
    // A Git that was killed leaves its lock, and applying a stash needs it.
    let locked = |note: String| {
        let lock = git_dir.join("index.lock");
        if matches!(lock.try_exists(), Ok(false)) {
            note
        } else {
            format!("{note} First {} has to go.", lock.display())
        }
    };
    if let Some(Held { by, quit }) = held {
        return if quit {
            format!(
                "Your uncommitted changes may not be back: the unfinished {by} holds them in \
                 commit {oid}. They come back when it is finished or aborted; if Git can do \
                 neither, `git {by} --quit` moves them to the stash list."
            )
        } else {
            locked(format!(
                "Your uncommitted changes may not be back: {marker} holds them in commit {oid}; \
                 `git stash apply {oid}` brings them back."
            ))
        };
    }
    let stored = refuse_symbolic_list(repo)
        .and_then(|()| stash_once(repo, &["stash", "store", "-m", AUTOSTASH_ENTRY, oid]))
        .and_then(|_| on_the_list(repo, oid));
    if let Err(why) = stored {
        return locked(format!(
            "Your uncommitted changes may not be back and are not on the stash list. \
             `git stash apply {oid}` brings them back; {marker} still names that commit. \
             Waylode could not store it: {}.",
            why.message().trim().trim_end_matches('.')
        ));
    }
    let short = &oid[..oid.len().min(12)];
    let kept = format!(
        "Your uncommitted changes may not be back. They are on the stash list as \
         \"{AUTOSTASH_ENTRY}\" (commit {short}): apply or pop that entry to get them back."
    );
    locked(match remove() {
        Ok(()) => kept,
        Err(_) if gone() => format!(
            "{kept} Git removed its marker meanwhile, so your changes may already be back; \
             the entry is a copy."
        ),
        Err(why) => format!(
            "{kept} {marker} could not be removed ({}), so Git may apply them again by itself.",
            why.message().trim()
        ),
    })
}

/// Refuses unless `oid` is an entry of the stash list, wherever on it.
fn on_the_list(repo: &Path, oid: &str) -> Result<(), CommandError> {
    if entries(repo)?.iter().any(|(entry, ..)| entry == oid) {
        return Ok(());
    }
    Err("the stash list does not show it".into())
}

/// What the stash list held, and where this checkout stood, before a push.
pub(crate) struct Before {
    entries: HashSet<String>,
    head: Option<String>,
    /// As `git stash` writes it in an entry's subject.
    branch: String,
}

/// The entry a push made. Every checkout shares the stash list, so the newest
/// entry need not be this push's.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Made {
    Nothing,
    One(String),
    /// More than one new entry fits, as two detached checkouts at one commit
    /// with one message do.
    Unsure,
}

/// `(commit, parents, subject)` of every stash entry.
fn entries(repo: &Path) -> Result<Vec<(String, String, String)>, CommandError> {
    if tip(repo)?.is_none() {
        return Ok(Vec::new());
    }
    let log = git_text(
        repo,
        &[
            "log",
            "-g",
            "--no-show-signature",
            "--format=%H%x00%P%x00%gs",
            "refs/stash",
            "--",
        ],
    )?;
    Ok(log
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\0');
            Some((
                fields.next()?.to_string(),
                fields.next()?.to_string(),
                fields.next()?.to_string(),
            ))
        })
        .collect())
}

pub(crate) fn before(repo: &Path) -> Result<Before, CommandError> {
    let head = git_captured(repo, &["rev-parse", "-q", "--verify", "HEAD"])?;
    let head = match head.status_code {
        0 => Some(String::from_utf8_lossy(&head.stdout).trim().to_string()),
        1 => None,
        code => {
            return Err(format!(
                "Git couldn't read HEAD (exit {code}): {}",
                String::from_utf8_lossy(&head.stderr).trim()
            )
            .into())
        }
    };
    let name = git_captured(repo, &["rev-parse", "--symbolic-full-name", "HEAD"])?;
    let name = String::from_utf8_lossy(&name.stdout);
    let branch = match name.trim() {
        "HEAD" => "(no branch)",
        full => full.strip_prefix("refs/heads/").unwrap_or(full),
    };
    Ok(Before {
        entries: entries(repo)?.into_iter().map(|(oid, ..)| oid).collect(),
        head,
        branch: branch.to_string(),
    })
}

/// The entry made since `before` by a push of this checkout with `message`: its
/// first parent is the commit the checkout stood on and its subject names the
/// branch, and the message when one was given.
pub(crate) fn made_since(
    repo: &Path,
    before: &Before,
    message: Option<&str>,
) -> Result<Made, CommandError> {
    let Some(head) = before.head.as_deref() else {
        return Ok(Made::Nothing);
    };
    // Git joins the lines of a message and collapses its blanks.
    let words = |text: &str| text.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
    let message = message.map(words).filter(|text| !text.is_empty());
    let mut ours = entries(repo)?
        .into_iter()
        .filter(|(oid, parents, subject)| {
            !before.entries.contains(oid)
                && parents.split(' ').next() == Some(head)
                && match &message {
                    Some(text) => words(subject) == words(&format!("On {}: {text}", before.branch)),
                    None => subject.starts_with(&format!("WIP on {}:", before.branch)),
                }
        });
    Ok(match (ours.next(), ours.next()) {
        (None, _) => Made::Nothing,
        (Some((oid, ..)), None) => Made::One(oid),
        _ => Made::Unsure,
    })
}

/// The file (or link) standing where a folder of `path` would be. Git reports
/// `path` as deleted then, and looking at it fails.
pub(crate) fn file_in_place_of_folder<'a>(repo: &Path, path: &'a Path) -> Option<&'a Path> {
    path.ancestors()
        .skip(1)
        .filter(|folder| !folder.as_os_str().is_empty())
        .filter(|folder| {
            std::fs::symlink_metadata(repo.join(folder)).is_ok_and(|meta| !meta.is_dir())
        })
        .last()
}

pub(crate) fn path_from_git(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// Every path the index or `HEAD` has, and whether each of them has it as a
/// submodule.
fn tracked_paths(repo: &Path) -> Result<BTreeMap<Vec<u8>, bool>, CommandError> {
    let mut listings: Vec<&[&str]> = vec![&["ls-files", "-s", "-z"]];
    // With no commit yet there is no tree, and Git refuses to stash.
    if git_captured(repo, &["rev-parse", "--verify", "-q", "HEAD"])?.success {
        listings.push(&["ls-tree", "-r", "-z", "--full-tree", "HEAD"]);
    }
    let unknown = || {
        CommandError::from(
            "Couldn't list the files Git tracks, so what Git would delete is unknown.",
        )
    };
    let mut paths = BTreeMap::new();
    for args in listings {
        let run = git_captured(repo, args)?;
        if !run.success || run.incomplete.is_some() {
            return Err(unknown());
        }
        for entry in run
            .stdout
            .split(|byte| *byte == 0)
            .filter(|e| !e.is_empty())
        {
            let tab = entry
                .iter()
                .position(|byte| *byte == b'\t')
                .ok_or_else(unknown)?;
            let submodule = entry.starts_with(b"160000 ");
            paths
                .entry(entry[tab + 1..].to_vec())
                .and_modify(|always| *always &= submodule)
                .or_insert(submodule);
        }
    }
    Ok(paths)
}

/// The first of `places`, short enough in its middle that the advice after it is
/// never cut off on screen, and how many more there are.
pub(crate) fn first_of<'a>(mut places: impl ExactSizeIterator<Item = &'a str>) -> Option<String> {
    const LONGEST: usize = 24;
    let more = places.len().saturating_sub(1);
    let place = places.next()?;
    let length = place.chars().count();
    let mut named = if length <= LONGEST {
        place.to_string()
    } else {
        let head = (LONGEST - 1) / 2;
        let start: String = place.chars().take(head).collect();
        let end: String = place.chars().skip(length - (LONGEST - 1 - head)).collect();
        format!("{start}\u{2026}{end}")
    };
    if more > 0 {
        named.push_str(&format!(" (and {more} more)"));
    }
    Some(named)
}

/// Refuses where a file and a folder have changed places among what is to be
/// overwritten: `chosen`, or the whole working tree when it is empty.
///
/// A stash would not keep all of what stands at such a place. Paths that only
/// `HEAD` has count too.
pub(crate) fn changed_places(repo: &Path, chosen: &[String]) -> Result<(), CommandError> {
    let chosen: Vec<String> = chosen
        .iter()
        .map(|path| {
            Path::new(path)
                .components()
                .filter_map(|part| match part {
                    Component::Normal(name) => Some(name.to_string_lossy()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("/")
        })
        .collect();
    let is_chosen = |path: &[u8]| {
        chosen.is_empty()
            || chosen.iter().any(|name| {
                name.is_empty()
                    || path
                        .strip_prefix(name.as_bytes())
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
            })
    };
    let mut folders = BTreeSet::new();
    let mut files = BTreeSet::new();
    for (bytes, submodule) in tracked_paths(repo)? {
        if !is_chosen(&bytes) {
            continue;
        }
        let path = path_from_git(&bytes);
        if let Some(file) = file_in_place_of_folder(repo, &path) {
            files.insert(file.display().to_string());
            continue;
        }
        let unknown = |e: std::io::Error| {
            CommandError::from(format!(
                "Couldn't look at {}, so what Git would delete is unknown: {e}",
                path.display()
            ))
        };
        let on_disk = repo.join(&path);
        match std::fs::symlink_metadata(&on_disk) {
            Ok(meta) if meta.is_dir() && !submodule => {
                if std::fs::read_dir(&on_disk)
                    .map_err(unknown)?
                    .next()
                    .is_some()
                {
                    folders.insert(path.display().to_string());
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(unknown(e)),
        }
    }
    let named = |places: &BTreeSet<String>| first_of(places.iter().map(String::as_str));
    if let Some(place) = named(&folders) {
        return Err(format!(
            "{place} is now a folder where Git has a file, and Git would delete what is in it. \
             Move the folder's files somewhere else first, or stage and commit the change."
        )
        .into());
    }
    if let Some(place) = named(&files) {
        return Err(format!(
            "{place} is now a file where Git has a folder, and Git would delete it. \
             Move that file somewhere else first, or stage and commit the change."
        )
        .into());
    }
    Ok(())
}

/// Refuses where a file marked assume-unchanged differs from Git: a stash of
/// the whole tree and a checkpoint restore would not keep that change. `first`
/// says what to do about it.
pub(crate) fn refuse_marked_edits(repo: &Path, first: &str) -> Result<(), CommandError> {
    let notes = index_notes(repo).map_err(|why| {
        CommandError::from(format!(
            "Couldn't compare the files marked assume-unchanged: {why}"
        ))
    })?;
    let files: Vec<&str> = notes
        .hidden
        .iter()
        .filter(|path| notes.assumed.contains(*path))
        .map(String::as_str)
        .collect();
    let are = if files.len() == 1 { "is" } else { "are" };
    let Some(named) = first_of(files.into_iter()) else {
        return Ok(());
    };
    Err(format!(
        "{named} {are} marked assume-unchanged and changed, and Git would drop the change. \
         {first}: git update-index --no-assume-unchanged <file>"
    )
    .into())
}

/// Runs a `git stash` command that writes, once. Git can have saved, applied or
/// dropped an entry before it fails: a second try would save another one, say
/// success over the failure, or drop another entry after the numbers moved.
///
/// `apply.whitespace` is off for it: set to fix or error, it changes what the
/// `git apply` inside leaves in a file, or fails it halfway.
pub(crate) fn stash_once(repo: &Path, args: &[&str]) -> Result<String, CommandError> {
    git_text_once_with_config(repo, args, &[("apply.whitespace", "nowarn")])
}

/// Says what a lock error means, after Git's own text. Only for a command that
/// is known to have changed nothing.
fn say_locked(error: CommandError) -> CommandError {
    if !is_transient_git_lock_error(error.message()) {
        return error;
    }
    error.wrap(|why| {
        format!(
            "{why}\nAnother Git command is running in this repository. Nothing was changed; \
             try again in a moment."
        )
    })
}

/// [`stash_once`] for `apply`, whose lock error can come after the files were
/// written: the stash list says nothing about that.
fn apply_once(repo: &Path, args: &[&str]) -> Result<String, CommandError> {
    stash_once(repo, args).map_err(|error| {
        if !is_transient_git_lock_error(error.message()) {
            return error;
        }
        error.wrap(|why| {
            format!("{why}\nA lock stopped Git. Look at the changed files before trying again.")
        })
    })
}

/// [`stash_once`] for `drop`: a lock error says nothing changed where the stash
/// list is as it was.
fn drop_once(repo: &Path, args: &[&str]) -> Result<String, CommandError> {
    let before = entries(repo)?;
    stash_once(repo, args).map_err(|error| {
        if entries(repo).is_ok_and(|after| after == before) {
            say_locked(error)
        } else {
            error
        }
    })
}

/// Refuses a `git stash push` of `chosen` where [`refuse_symbolic_list`],
/// [`changed_places`] and [`refuse_filtered_loss`] do and, for the whole working
/// tree, where [`refuse_marked_edits`] does. Writes nothing.
pub(crate) fn refuse_push(
    repo: &Path,
    chosen: &[String],
    untracked: bool,
) -> Result<(), CommandError> {
    refuse_symbolic_list(repo)?;
    changed_places(repo, chosen)?;
    // A selection leaves a marked file alone.
    if chosen.is_empty() {
        refuse_marked_edits(repo, "Stash a selection, or clear the mark")?;
    }
    changed_paths(repo, chosen, untracked)
        .and_then(|paths| refuse_filtered_loss(repo, &paths, Kept::Disk))
}

/// Runs a `git stash push`, given without `git`, with the paths it chooses
/// (none for the whole working tree) and the message it carries. Refuses first,
/// for every caller, where [`refuse_push`] does.
/// Returns what Git printed and the entry it made.
///
/// `git stash push` can save the entry, take the changes out of the files and
/// then fail, so a failure is read against the stash list before and after.
pub(crate) fn push(
    repo: &Path,
    args: &[&str],
    chosen: &[String],
    message: Option<&str>,
) -> Result<(String, Made), PushError> {
    refuse_push(repo, chosen, args.contains(&"-u")).map_err(PushError::Refused)?;
    let before = before(repo).map_err(PushError::NothingSaved)?;
    against_the_list(repo, &before, message, stash_once(repo, args))
}

/// Whether the stash list was read and holds the entries it did `before`.
fn list_unchanged(repo: &Path, before: &Before) -> bool {
    entries(repo).is_ok_and(|now| {
        now.into_iter().map(|(oid, ..)| oid).collect::<HashSet<_>>() == before.entries
    })
}

/// For a push with no entry of its own where the list can't show that none was
/// saved: it changed, or it couldn't be read.
fn unsure_whether_saved(error: CommandError) -> PushError {
    PushError::Saved(error.wrap(|why| {
        format!(
            "Waylode couldn't tell whether something was saved. Look at the stash list. Git \
             said: {why}"
        )
    }))
}

/// What a push that answered `pushed` did, read off the stash list.
fn against_the_list(
    repo: &Path,
    before: &Before,
    message: Option<&str>,
    pushed: Result<String, CommandError>,
) -> Result<(String, Made), PushError> {
    match (pushed, made_since(repo, before, message)) {
        (Ok(printed), Ok(made)) => Ok((printed, made)),
        // None of this push's, which is not to say none: `HEAD` can have moved
        // under it.
        (Err(error), Ok(Made::Nothing)) => Err(if list_unchanged(repo, before) {
            PushError::NothingSaved(say_locked(error))
        } else {
            unsure_whether_saved(error)
        }),
        (Err(error), Ok(Made::One(oid))) => {
            Err(PushError::Saved(saved_but_failed(repo, &oid, error)))
        }
        (Err(error), Ok(Made::Unsure)) => Err(PushError::Saved(error.wrap(|why| {
            format!(
                "Git stopped partway. Look in the Stash list before going on: more than one new \
                 entry could be this one. Git said: {why}"
            )
        }))),
        (Ok(_), Err(error)) => Err(PushError::Saved(error.wrap(|why| {
            format!("Git ran the stash; look for its entry in the Stash list. {why}")
        }))),
        (Err(error), Err(_)) => Err(PushError::Saved(error.wrap(|why| {
            format!(
                "Git failed, and Waylode couldn't read the stash list afterwards. Look there \
                 before changing anything. Git said: {why}"
            )
        }))),
    }
}

/// Refuses a Git that has no `stash push --staged`.
fn require_git_for_staged(git: &GitPreflight) -> Result<(), CommandError> {
    let needs = "Stashing only what is staged needs Git 2.35 or newer";
    match git.version.as_deref().and_then(parse_git_version) {
        Some(found) if found >= STASH_STAGED => Ok(()),
        Some((major, minor, patch)) => {
            Err(format!("{needs}, and this one is {major}.{minor}.{patch}.").into())
        }
        None => Err(format!(
            "{needs}, and Waylode couldn't tell which Git this is. {}",
            git.message.as_deref().unwrap_or_default()
        )
        .into()),
    }
}

/// Refuses when `refs/stash` is a symbolic ref. Git would put a stash on the
/// ref it points at, a branch for example, and has no option against that.
pub(crate) fn refuse_symbolic_list(repo: &Path) -> Result<(), CommandError> {
    match symbolic_ref_target(repo, "refs/stash")? {
        None => Ok(()),
        Some(target) => Err(format!(
            "The stash list of this repository is only a pointer to {target}, so Waylode leaves \
             it alone. `git symbolic-ref --delete refs/stash` removes the pointer and leaves \
             {target} as it is."
        )
        .into()),
    }
}

/// [`refuse_symbolic_list`] where an operation in this checkout holds changes it
/// stashed on its own: going on or aborting can put them on the stash list.
pub(crate) fn refuse_symbolic_list_under_autostash(repo: &Path) -> Result<(), CommandError> {
    let git_dir = resolve_git_dir(repo)?;
    let waiting = [
        "MERGE_AUTOSTASH",
        "rebase-merge/autostash",
        "rebase-apply/autostash",
    ];
    if waiting.iter().any(|file| git_dir.join(file).exists()) {
        refuse_symbolic_list(repo)?;
    }
    Ok(())
}

/// Most changed files with a filter that are compared, and the largest of them.
const MAX_FILTERED_FILES: usize = 200;
const MAX_FILTERED_BYTES: u64 = 16 * 1024 * 1024;

/// Which state of a file a stash keeps.
#[derive(Clone, Copy)]
enum Kept {
    Index,
    Disk,
}

/// Every path a stash of `chosen` (all, when empty) takes something from.
fn changed_paths(
    repo: &Path,
    chosen: &[String],
    untracked: bool,
) -> Result<Vec<Vec<u8>>, CommandError> {
    let specs: Vec<String> = chosen
        .iter()
        .map(|path| format!(":(literal){path}"))
        .collect();
    let mut args = vec![
        "status",
        "--porcelain=v1",
        "-z",
        "--no-renames",
        "--ignore-submodules=all",
        if untracked {
            "--untracked-files=all"
        } else {
            "--untracked-files=no"
        },
        "--",
    ];
    args.extend(specs.iter().map(String::as_str));
    let run = git_captured(repo, &args)?;
    if !run.success || run.incomplete.is_some() {
        return Err("Couldn't list the changed files, so Waylode can't stash them safely.".into());
    }
    Ok(run
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|record| record.get(3..))
        .filter(|path| !path.is_empty())
        .map(<[u8]>::to_vec)
        .collect())
}

/// Whether the filter named `filter` could drop part of a file on the way in.
/// Not when nothing is configured to run, and not for Git LFS and git-crypt as
/// they set themselves up. Settings that can't be read count as yes.
fn filter_needs_comparing(repo: &Path, filter: &str) -> bool {
    let setting = |key: &str| {
        config_get_exact(repo, &format!("filter.{filter}.{key}"))
            .map(|value| value.filter(|command| !command.is_empty()))
    };
    let (Ok(clean), Ok(process)) = (setting("clean"), setting("process")) else {
        return true;
    };
    // Git takes `process` before `clean`.
    match (clean.as_deref(), process.as_deref()) {
        (None, None) => false,
        (
            Some("git-lfs clean -- %f"),
            None | Some("git-lfs filter-process" | "git-lfs filter-process --skip"),
        ) if filter == "lfs" => {
            // An extension is a further program the content goes through.
            !git_captured(repo, &["config", "--get-regexp", r"^lfs\.extension\."])
                .is_ok_and(|run| run.status_code == 1 && run.stdout.is_empty())
        }
        (Some(clean), None) => {
            !(known_not_to_take_code(clean)
                && plain_words(clean).is_some_and(|words| {
                    matches!(words.as_slice(), [program, mode, ..]
                        if program == "git-crypt" && mode == "clean")
                }))
        }
        _ => true,
    }
}

/// Whether what the stash keeps of `path`, taken back through its filter, is
/// what the disk holds now; `None` when that couldn't be found out.
fn comes_back(repo: &Path, path: &str, kept: Kept, on_disk: &[u8]) -> Option<bool> {
    let out = |args: &[&str]| {
        git_captured(repo, args)
            .ok()
            .filter(|run| run.success && run.incomplete.is_none())
            .map(|run| run.stdout)
    };
    let at = format!("--path={path}");
    let blob = match kept {
        Kept::Index => format!(":0:{path}"),
        // The object the stash would write, so it can be read back.
        Kept::Disk => {
            let oid = out(&["hash-object", "-w", &at, "--", path])?;
            String::from_utf8_lossy(&oid).trim().to_string()
        }
    };
    out(&["cat-file", "--filters", &at, &blob]).map(|back| back == on_disk)
}

/// Whether Git, taking the file at `path` in and writing it out again, would
/// write what the disk holds now; `None` when that couldn't be found out.
pub(crate) fn file_comes_back(repo: &Path, path: &str) -> Option<bool> {
    let on_disk = std::fs::read(repo.join(path)).ok()?;
    comes_back(repo, path, Kept::Disk, &on_disk)
}

/// Refuses where a `filter` attribute's clean step drops something from a file:
/// Git sees no difference, the entry doesn't hold it, and writing the file
/// again loses it.
fn refuse_filtered_loss(repo: &Path, paths: &[Vec<u8>], kept: Kept) -> Result<(), CommandError> {
    if paths.is_empty() {
        return Ok(());
    }
    let asked: Vec<u8> = paths
        .iter()
        .flat_map(|path| path.iter().copied().chain([0]))
        .collect();
    let run = git_captured_with_stdin(repo, &["check-attr", "--stdin", "-z", "filter"], &asked)?;
    if !run.success || run.incomplete.is_some() {
        return Err(
            "Couldn't read which files have a filter, so Waylode can't stash safely.".into(),
        );
    }
    let fields: Vec<&[u8]> = run.stdout.split(|byte| *byte == 0).collect();
    let (answers, _) = fields.as_chunks::<3>();
    let (mut lost, mut large, mut unchecked) = (Vec::new(), Vec::new(), Vec::new());
    let mut compare = Vec::new();
    let mut filters: BTreeMap<&[u8], bool> = BTreeMap::new();
    for [path, _, value] in answers {
        if matches!(*value, b"unspecified" | b"unset") {
            continue;
        }
        let needed = *filters.entry(*value).or_insert_with(|| {
            std::str::from_utf8(value).map_or(true, |name| filter_needs_comparing(repo, name))
        });
        if !needed {
            continue;
        }
        let file = path_from_git(path);
        match std::fs::symlink_metadata(repo.join(&file)) {
            // A filter is for the content of files.
            Ok(meta) if !meta.is_file() => {}
            Ok(meta) => compare.push((*path, file, meta.len())),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) => {}
            Err(_) => unchecked.push(file.display().to_string()),
        }
    }
    if compare.len() > MAX_FILTERED_FILES {
        return Err(format!(
            "More than {MAX_FILTERED_FILES} of these files have a filter, too many to compare. \
             Stash fewer at a time."
        )
        .into());
    }
    for (path, file, length) in compare {
        let name = file.display().to_string();
        if length > MAX_FILTERED_BYTES {
            large.push(name);
            continue;
        }
        let same = std::str::from_utf8(path).ok().and_then(|path| {
            let on_disk = std::fs::read(repo.join(&file)).ok()?;
            comes_back(repo, path, kept, &on_disk)
        });
        match same {
            Some(true) => {}
            Some(false) => lost.push(name),
            None => unchecked.push(name),
        }
    }
    let named = |files: &[String]| first_of(files.iter().map(String::as_str));
    let why = if let Some(file) = named(&lost) {
        format!(
            "{file} holds something its Git filter wouldn't bring back, so the stash would lose \
             it. Copy the file elsewhere, or take that part out, first."
        )
    } else if let Some(file) = named(&large) {
        format!(
            "{file} is too large to check what its Git filter would drop, so Waylode doesn't \
             stash it. Stash other files, or move this one aside."
        )
    } else if let Some(file) = named(&unchecked) {
        format!(
            "Waylode couldn't check what the Git filter of {file} would drop, so it doesn't \
             stash it."
        )
    } else {
        return Ok(());
    };
    Err(why.into())
}

/// What the index holds against `HEAD`, as far as a staged stash cares.
struct Staged {
    /// New files staged by name alone (`git add -N`).
    intent_to_add: usize,
}

/// Refuses what `git stash push --staged` can't do in one piece. Git saves the
/// entry first and only then takes the staged changes out of the index and the
/// files, so it has to be known beforehand that the second step goes through.
fn check_staged(repo: &Path) -> Result<Staged, CommandError> {
    crate::engine::git_writer::GitWriter::refuse_if_parked(repo, "stash")?;
    let unknown =
        || CommandError::from("Couldn't read what is staged, so Waylode can't stash it safely.");
    let run = git_captured(
        repo,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--no-renames",
            "--untracked-files=no",
            "--ignore-submodules=dirty",
        ],
    )?;
    if !run.success || run.incomplete.is_some() {
        return Err(unknown());
    }
    let marked = index_notes(repo).map_err(|why| {
        CommandError::from(format!(
            "Couldn't compare the files marked as unchanged: {why}"
        ))
    })?;
    let mut intent_to_add = 0;
    let mut written = Vec::new();
    let (mut unmerged, mut differ, mut standing) = (Vec::new(), Vec::new(), Vec::new());
    let (mut files, mut submodules) = (0_usize, 0_usize);
    for record in run
        .stdout
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        let fields: Vec<&[u8]> = record.splitn(9, |byte| *byte == b' ').collect();
        if fields[0] == b"u" {
            let path = record.splitn(11, |byte| *byte == b' ').nth(10);
            unmerged.push(String::from_utf8_lossy(path.ok_or_else(unknown)?).into_owned());
            continue;
        }
        let [kind, state, _, in_head, in_index, _, _, _, path] = fields.as_slice() else {
            return Err(unknown());
        };
        let (&[b'1'], &[staged, unstaged]) = (*kind, *state) else {
            return Err(unknown());
        };
        if staged == b'.' {
            intent_to_add += usize::from(unstaged == b'A');
            continue;
        }
        let gone = staged == b'D';
        let submodule = *(if gone { in_head } else { in_index }) == b"160000";
        if submodule {
            submodules += 1;
        } else {
            files += 1;
            if !gone {
                written.push(path.to_vec());
            }
        }
        let file = path_from_git(path);
        let name = file.display().to_string();
        let on_disk = std::fs::symlink_metadata(repo.join(&file));
        if let Err(error) = &on_disk {
            use std::io::ErrorKind::{NotADirectory, NotFound};
            if !matches!(error.kind(), NotFound | NotADirectory) {
                return Err(format!("Couldn't look at {name}: {error}").into());
            }
        }
        if gone {
            // A file or a link where a folder of the path was is in the way too.
            if on_disk.is_ok() || file_in_place_of_folder(repo, &file).is_some() {
                standing.push(name);
            }
        } else if unstaged != b'.'
            || (on_disk.is_err() && !submodule)
            || marked
                .hidden
                .iter()
                .any(|hidden| hidden.as_bytes() == *path)
        {
            differ.push(name);
        }
    }
    let named = |places: &[String]| first_of(places.iter().map(String::as_str));
    if let Some(file) = named(&unmerged) {
        return Err(format!("{file} has an unresolved conflict. Resolve it first.").into());
    }
    if let Some(file) = named(&differ) {
        return Err(format!(
            "{file} is staged and also differs on disk, and Git can't take only the staged part \
             out. Stage the rest of the file, or stash it in another way."
        )
        .into());
    }
    if let Some(file) = named(&standing) {
        return Err(format!(
            "{file} is staged as deleted or renamed, but something on disk is in its place, \
             ignored files included. Move that somewhere else first."
        )
        .into());
    }
    if files == 0 {
        return Err(if submodules == 0 {
            "Nothing is staged.".into()
        } else {
            "Only submodules are staged, and Git doesn't stash those on their own.".into()
        });
    }
    refuse_filtered_loss(repo, &written, Kept::Index)?;
    Ok(Staged { intent_to_add })
}

/// Runs the push of the staged changes, once, and reads what it did off the
/// stash list. A success that saved nothing is an error too.
fn run_staged(repo: &Path, args: &[&str], message: &str, before: &Before) -> Result<(), PushError> {
    let pushed = stash_once(repo, args);
    match against_the_list(repo, before, Some(message), pushed) {
        Ok((printed, Made::Nothing)) => Err(if list_unchanged(repo, before) {
            PushError::NothingSaved(
                format!("Git saved nothing. Git said: {}", printed.trim()).into(),
            )
        } else {
            unsure_whether_saved(printed.trim().into())
        }),
        Ok(_) => Ok(()),
        Err(PushError::Saved(error)) => {
            Err(PushError::Saved(error.wrap(|why| {
                format!("{why} Trying again can save another entry.")
            })))
        }
        Err(other) => Err(other),
    }
}

/// Runs `git stash push --staged -m <message>`, given without `git`. Returns
/// what the person should know about what was left, if anything.
pub(crate) fn push_staged(repo: &Path, args: &[&str], message: &str) -> Result<String, PushError> {
    require_git_for_staged(&git_preflight()).map_err(PushError::Refused)?;
    // Before the list is read: reading follows the pointer.
    refuse_symbolic_list(repo).map_err(PushError::Refused)?;
    let staged = check_staged(repo).map_err(PushError::Refused)?;
    // After the checks, which can take seconds: what is read here is what the
    // push's own entry is told apart by.
    let before = before(repo).map_err(PushError::NothingSaved)?;
    if before.head.is_none() {
        return Err(PushError::Refused(
            "Git found no commit at HEAD, so it can't stash.".into(),
        ));
    }
    run_staged(repo, args, message, &before)?;
    Ok(match staged.intent_to_add {
        0 => String::new(),
        1 => "1 file added with intent to add is no longer in the index. It is still on disk."
            .to_string(),
        n => format!(
            "{n} files added with intent to add are no longer in the index. They are still on \
             disk."
        ),
    })
}

/// What is certain after a push that saved `oid` and then failed. Which command
/// puts the files back depends on how far Git got, so none is promised.
fn saved_but_failed(repo: &Path, oid: &str, error: CommandError) -> CommandError {
    let subject = git_text(repo, &["log", "-1", "--format=%s", oid])
        .map(|text| text.trim().to_string())
        .unwrap_or_else(|_| "stash@{0}".to_string());
    let short = &oid[..oid.len().min(10)];
    error.wrap(|why| {
        format!(
            "Git stopped partway. The stash entry \"{subject}\" ({short}) was saved and nothing \
             in it is lost. Look at it before going on: git stash show -p --include-untracked \
             {short}. Git said: {why}"
        )
    })
}

/// Records an anonymous `git stash create` commit capturing tracked working-tree
/// and index modifications without touching the working tree, the index, or
/// `refs/stash` (`git stash list` stays unchanged). Returns `Ok(None)` when
/// there are no tracked modifications (or on an unborn branch with no `HEAD`).
pub fn stash_create(repo_path: &str) -> Result<Option<String>, CommandError> {
    let repo = validate_repo(repo_path)?;
    stash_create_in(&repo)
}

/// Gated [`stash_create`] that also refuses when the repository is parked
/// mid-operation (merge, rebase, cherry-pick) so unmerged index state never
/// turns into a confusing snapshot error.
pub(crate) fn stash_create_with_gate(
    repo_path: &str,
    gate: crate::engine::worktree::GitWriteGate<'_>,
) -> Result<Option<String>, CommandError> {
    let repo = validate_repo(repo_path)?;
    if let Some(parked) = crate::engine::repo_op::detect(&repo)? {
        return Err(format!(
            "Cannot snapshot uncommitted changes while a {} is in progress. Finish or abort it first.",
            parked.kind.label()
        )
        .into());
    }
    let lock = worktree_mutation_lock(&repo);
    let _guard = lock.lock()?;
    let create = HostCommand::git(["stash", "create"]);
    let allowed = create.args().judged_in(&repo, gate)?;
    allowed.run(|repo, _| stash_create_in(repo))
}

/// Applies an anonymous or stack stash commit `oid` into `worktree_path` with
/// `--index` preserved; on conflict, resets and cleans `worktree_path` back to
/// an empty porcelain status before returning an error.
pub fn apply_oid(worktree_path: &str, oid: &str) -> Result<(), CommandError> {
    apply_oid_with_gate(worktree_path, oid, &mut |_| Ok(())).map_err(Into::into)
}

/// Gated variant of [`apply_oid`]. Every git write (`stash apply`, and the
/// conflict rollback `reset --hard HEAD` + `clean -fd`) passes through `gate`
/// before the first one runs, so a gate that stops answering cannot leave the
/// worktree half changed.
pub(crate) fn apply_oid_with_gate(
    worktree_path: &str,
    oid: &str,
    gate: crate::engine::worktree::GitWriteGate<'_>,
) -> Result<(), StashApplyError> {
    let worktree = validate_repo(worktree_path)?;
    validate_oid(oid)?;
    if let Some(parked) = crate::engine::repo_op::detect(&worktree)? {
        return Err(StashApplyError::Git(
            format!(
                "Cannot apply stash changes while a {} is in progress. Finish or abort it first.",
                parked.kind.label()
            )
            .into(),
        ));
    }
    let lock = worktree_mutation_lock(&worktree);
    let _guard = lock.lock()?;

    let apply = HostCommand::git(["stash", "apply", "--index"]).stash_entry(oid);
    let clean = HostCommand::git(["clean", "-fd"]);
    let allowed = apply.args().judged_in(&worktree, gate)?;
    let way_back = [
        GateArgv::plain_args(&["reset", "--hard", "HEAD"]).judged_in(&worktree, gate)?,
        clean.args().judged_in(&worktree, gate)?,
    ];
    match allowed.run(stash_once) {
        Ok(_) => Ok(()),
        Err(apply_err) => {
            let rollback_err = rollback_clean_worktree(&worktree, way_back);
            if let Err(rb) = rollback_err {
                return Err(StashApplyError::RollbackFailed(format!(
                    "Applying stash {oid} failed ({}); resetting the target worktree also failed ({}).",
                    apply_err.message(),
                    rb.message()
                )));
            }
            Err(apply_failure(oid, apply_err))
        }
    }
}

/// Why changes did not apply to a worktree that has since been reset.
fn apply_failure(oid: &str, error: CommandError) -> StashApplyError {
    if is_transient_git_lock_error(error.message()) {
        return StashApplyError::Git(error.wrap(|why| {
            format!(
                "Another Git command is running in this repository, so the changes from {oid} \
                 weren't applied. The target worktree was reset cleanly; try again in a moment. \
                 Git said: {why}"
            )
        }));
    }
    StashApplyError::Conflict(format!(
        "Applying uncommitted changes from {oid} conflicted: {}. Target worktree was reset cleanly.",
        error.message()
    ))
}

/// Runs the way back, which was allowed before there was anything to undo.
fn rollback_clean_worktree(
    worktree: &Path,
    way_back: [Allowed<'_>; 2],
) -> Result<(), CommandError> {
    for command in way_back {
        command.run(git_text)?;
    }
    let residual = git_text(
        worktree,
        &["status", "--porcelain", "--untracked-files=normal"],
    )?;
    if !residual.trim().is_empty() {
        return Err(format!(
            "target worktree still has residual changes after rollback: {}",
            residual.trim()
        )
        .into());
    }
    Ok(())
}

#[doc(hidden)]
pub fn stash_create_in(repo: &Path) -> Result<Option<String>, CommandError> {
    let head_check =
        crate::engine::git_cli::git_captured(repo, &["rev-parse", "--verify", "-q", "HEAD"])?;
    if !head_check.success {
        return Ok(None);
    }
    let create = [
        "-c",
        "user.name=GitPulse",
        "-c",
        "user.email=gitpulse@local",
        "-c",
        "commit.gpgsign=false",
        "stash",
        "create",
        "gitpulse-op-snapshot",
    ];
    let out = match git_text(repo, &create) {
        Ok(out) => out,
        Err(why) => create_with_intended_staged(repo, &create)?.ok_or(why)?,
    };
    let oid = out.trim();
    if oid.is_empty() {
        return Ok(None);
    }
    validate_oid(oid)?;
    Ok(Some(oid.to_string()))
}

/// Runs `create` again in a copy of the index where each file added with intent
/// to add is staged. Git makes no stash while the index only names a file, and
/// taking the name out would leave the file's content out of the stash. `None`
/// when there is no such file, so that is not what was in the way.
fn create_with_intended_staged(
    repo: &Path,
    create: &[&str],
) -> Result<Option<String>, CommandError> {
    let intended = git_captured(
        repo,
        &[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--diff-filter=A",
        ],
    )?;
    if !intended.success || intended.incomplete.is_some() || intended.stdout.is_empty() {
        return Ok(None);
    }
    let index = TempIndex::create(None)?;
    if !index.seed_from(&resolve_git_dir(repo)?.join("index"))? {
        return Ok(None);
    }
    let mut stage = STAGING_FLAGS.to_vec();
    stage.extend(["update-index", "--add", "--remove", "-z", "--stdin"]);
    git_with_index(repo, &index.path, &stage, &intended.stdout)?;
    let out = git_with_index(repo, &index.path, create, b"")?;
    Ok(Some(String::from_utf8_lossy(&out).into_owned()))
}

pub(super) fn list_in(repo: &Path) -> Result<StashList, CommandError> {
    let (raw, incomplete) = crate::engine::ref_cache::git_text_capped(
        repo,
        &["refs/stash", "logs/refs/stash"],
        &[
            "stash",
            "list",
            "-z",
            "-n",
            &(MAX_STASH_ENTRIES + 1).to_string(),
            "--format=%gd%x00%H%x00%ct%x00%gs",
        ],
        MAX_STASH_LIST_BYTES,
    )?;
    let mut report = parse_stash_list(&raw);
    report.truncated |= incomplete.is_some();
    Ok(report)
}

/// Renders the diff a stash entry would apply.
///
/// Addressed by object id, so a shifting stack cannot make this show the wrong
/// entry — it is a read, and a read of the wrong thing is still wrong.
pub fn show(repo_path: &str, oid: &str) -> Result<DiffPayload, CommandError> {
    show_with_options(repo_path, oid, false)
}

/// [`show`] with optional `-w` whitespace filtering.
pub fn show_with_options(
    repo_path: &str,
    oid: &str,
    ignore_whitespace: bool,
) -> Result<DiffPayload, CommandError> {
    let repo = validate_repo(repo_path)?;
    validate_oid(oid)?;
    // `-u` includes files the stash captured as untracked, which are otherwise
    // invisible in the preview and then appear on apply.
    // Budgeted like every other diff: a stash of a large refactor is the same
    // 40 MB payload a commit diff is, and it lands in the same viewer.
    let mut args = vec![
        "stash",
        "show",
        "-p",
        "--no-ext-diff",
        "--no-textconv",
        "-u",
    ];
    if ignore_whitespace {
        args.push("-w");
    }
    args.push(oid);
    let (text, incomplete) = crate::engine::git_cli::git_text_capped(
        repo.as_path(),
        &args,
        crate::engine::budget::MAX_DIFF_BYTES,
    )?;
    Ok(DiffPayload {
        text: if incomplete.is_some() {
            crate::engine::budget::drop_partial_last_line(text)
        } else {
            text
        },
        truncated: incomplete.is_some(),
        truncation_reason: incomplete.map(|reason| reason.describe()),
    })
}

/// The files [`show`] changes, untracked ones included, with their counts. The
/// list has a budget of its own, so it names files past the end of a cut patch.
pub fn files(repo_path: &str, oid: &str) -> Result<CompareFiles, CommandError> {
    let repo = validate_repo(repo_path)?;
    validate_oid(oid)?;
    let (stdout, cut) = crate::engine::git_cli::git_text_capped(
        repo.as_path(),
        &[
            "stash",
            "show",
            "--numstat",
            "-z",
            "--no-ext-diff",
            "--no-textconv",
            "-u",
            oid,
        ],
        crate::engine::budget::MAX_COMMIT_NUMSTAT_BYTES,
    )?;
    Ok(CompareFiles {
        files: parse_numstat_files(&stdout),
        truncated: cut.is_some(),
        truncation_reason: cut.map(|reason| reason.describe()),
    })
}

/// One file of [`show`].
///
/// `git stash show` takes no path, so this reads what it reads: the entry
/// against its first parent, and for a path that is not in there the third
/// parent, a commit without parents that holds the untracked files.
pub fn show_file(
    repo_path: &str,
    oid: &str,
    file_path: &str,
    ignore_whitespace: bool,
) -> Result<DiffPayload, CommandError> {
    let repo = validate_repo(repo_path)?;
    validate_oid(oid)?;
    let base = format!("{oid}^1");
    let tracked = GitReader::file_diff_paired(
        &repo,
        PatchSource::Between {
            from: &base,
            to: oid,
        },
        file_path,
        ignore_whitespace,
    )?;
    if tracked.truncated || !tracked.text.is_empty() {
        return Ok(tracked);
    }
    let untracked = format!("{oid}^3");
    if !git_captured(&repo, &["rev-parse", "--verify", "--quiet", &untracked])?.success {
        return Ok(tracked);
    }
    GitReader::file_diff_paired(
        &repo,
        PatchSource::Commit(&untracked),
        file_path,
        ignore_whitespace,
    )
}

/// The argv an action would execute against `selector`.
///
/// Shared by the write gate and the executor so the judged line is the run
/// line. `apply` is addressed by object id (git accepts one there) and the
/// index-only verbs by selector, after the selector has been proven to still
/// hold `oid`. `branch` takes an object id too, and then drops nothing itself.
pub fn action_argv(
    action: StashAction,
    selector: &str,
    oid: &str,
    options: &StashActionOptions,
) -> HostCommand {
    match action {
        StashAction::Apply => HostCommand::git(["stash", "apply"])
            .word_if(options.restore_index, "--index")
            .stash_entry(oid),
        StashAction::Pop => HostCommand::git(["stash", "pop"])
            .word_if(options.restore_index, "--index")
            .stash_entry(selector),
        StashAction::Drop => HostCommand::git(["stash", "drop"]).stash_entry(selector),
        StashAction::Branch => {
            let name = options.branch_name.as_deref().unwrap_or_default();
            HostCommand::git(["stash", "branch"])
                .checked_reference(name, validate_short_ref_name(name).is_ok())
                .stash_entry(oid)
        }
    }
}

fn branch_exists(repo: &Path, name: &str) -> Result<bool, CommandError> {
    let full = format!("refs/heads/{name}");
    Ok(git_captured(repo, &["show-ref", "--verify", "--quiet", &full])?.success)
}

/// [`run_action_with_options`] with the options of a plain `git stash <action>`.
pub fn run_action_with<J, V>(
    repo_path: &str,
    action: StashAction,
    index: usize,
    expected_oid: &str,
    judge: J,
) -> Result<(V, String), CommandError>
where
    J: FnMut(&GateArgv<'_>) -> Result<V, CommandError>,
{
    let plain = StashActionOptions::default();
    run_action_with_options(repo_path, action, index, expected_oid, &plain, judge)
}

/// Applies, pops, drops, or makes a branch from the entry at `index`, which the
/// caller asserts currently holds `expected_oid`.
///
/// `judge` sees every argv about to run, before the first of them, and is
/// called under the repository lock, after the index has been re-verified — so
/// the gate cannot approve a line computed from a stack that has since moved.
/// The verdict returned is the last one.
pub fn run_action_with_options<J, V>(
    repo_path: &str,
    action: StashAction,
    index: usize,
    expected_oid: &str,
    options: &StashActionOptions,
    mut judge: J,
) -> Result<(V, String), CommandError>
where
    J: FnMut(&GateArgv<'_>) -> Result<V, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    validate_oid(expected_oid)?;
    let branch_name = options.branch_name.as_deref().unwrap_or_default();
    if action == StashAction::Branch {
        validate_short_ref_name(branch_name)?;
    }
    // Canonical lock order: per-worktree lock before common-directory lock.
    let wt_lock = worktree_mutation_lock(&repo);
    let _wt_guard = wt_lock.lock()?;
    let lock = repo_mutation_lock(&repo);
    let _guard = lock.lock()?;

    // Re-read the stack under the lock. Anything the caller believed about it
    // is a claim from before it took the lock.
    let entries = list_in(&repo)?;
    let Some(entry) = entries.entries.iter().find(|e| e.index == index) else {
        return Err(stale(format!(
            "Stash entry {index} no longer exists — the stash stack now holds {} entr{}. \
             {STALE_STACK_HINT}",
            entries.entries.len(),
            if entries.entries.len() == 1 {
                "y"
            } else {
                "ies"
            }
        )));
    };
    if !entry.oid.eq_ignore_ascii_case(expected_oid) {
        // The single failure this module exists to prevent: another worktree,
        // client or agent pushed or dropped a stash, every index shifted, and
        // `drop` would now destroy work the user never saw.
        return Err(stale(format!(
            "Stash entry {index} changed since it was listed — it now holds \"{}\". \
             {STALE_STACK_HINT}",
            entry.subject
        )));
    }

    let argv = |action| action_argv(action, &entry.selector, &entry.oid, options);
    match action {
        StashAction::Apply => {
            let apply = argv(StashAction::Apply);
            let verdict = judge(&apply.line())?;
            Ok((verdict, apply_once(repo.as_path(), &apply.args())?))
        }
        StashAction::Drop => {
            let drop = argv(StashAction::Drop);
            let verdict = judge(&drop.line())?;
            let output = drop_once(repo.as_path(), &drop.args())?;
            verify_dropped_entry(repo.as_path(), action, &entry.oid, &output)?;
            Ok((verdict, output))
        }
        StashAction::Pop => {
            let (apply, drop) = (argv(StashAction::Apply), argv(StashAction::Drop));
            judge(&apply.line())?;
            let verdict = judge(&drop.line())?;
            let output = pop_entry(repo.as_path(), action, index, entry, &apply, &drop)?;
            Ok((verdict, output))
        }
        StashAction::Branch => {
            if branch_exists(repo.as_path(), branch_name)? {
                return Err(format!(
                    "A branch named '{branch_name}' already exists. Nothing was changed; choose \
                     another name."
                )
                .into());
            }
            let (branch, drop) = (argv(StashAction::Branch), argv(StashAction::Drop));
            judge(&branch.line())?;
            let verdict = judge(&drop.line())?;
            let done = pop_entry(repo.as_path(), action, index, entry, &branch, &drop);
            // Git makes and checks out the branch before it restores anything,
            // so a failure can still leave the person on it.
            if !branch_exists(repo.as_path(), branch_name).unwrap_or(false) {
                return done.map(|output| (verdict, output));
            }
            let made = |error: CommandError| {
                error.wrap(|why| {
                    format!("{why}\nThe new branch '{branch_name}' was made and is checked out.")
                })
            };
            // An edge kept from a deleted branch of the same name is not this
            // one's. What became of the entry is said first if both fail.
            let cleared = GitWriter::clear_stack_metadata(repo.as_path(), branch_name);
            let output = done.map_err(made)?;
            cleared.map_err(|error| {
                made(error.wrap(|why| {
                    format!(
                        "The stash was restored and removed, but the old stack record of \
                         '{branch_name}' couldn't be cleared: {why}"
                    )
                }))
            })?;
            Ok((verdict, output))
        }
    }
}

/// `git stash pop`, done as the two steps it is, each bound to the confirmed
/// entry.
///
/// `pop stash@{n}` applies whatever sits at `n` and only then names it, so an
/// outside `git stash push` after the listing would put someone else's changes
/// in the working tree before anything could notice. Instead:
///
/// 1. The index is re-resolved right before touching anything; a different
///    oid there refuses with nothing applied and nothing dropped.
/// 2. `git stash apply <oid>` applies the confirmed entry itself, by object id,
///    so it cannot hit the wrong one. A failure (a conflict) drops nothing, as
///    `pop` itself does not.
/// 3. Only then the verified drop: the entry git removes must be the confirmed
///    one, or it is stored back and the error says the confirmed changes were
///    applied.
///
/// The gate has judged both lines, `apply` and `drop`. For
/// [`StashAction::Branch`], `apply` is the `git stash branch <name> <oid>` line,
/// which restores by object id and leaves the entry on the stack.
fn pop_entry(
    repo: &Path,
    action: StashAction,
    index: usize,
    entry: &StashEntry,
    apply: &HostCommand,
    drop: &HostCommand,
) -> Result<String, CommandError> {
    let held = git_text(repo, &["rev-parse", "--verify", "--quiet", &entry.selector])
        .map(|text| text.trim().to_string())
        .unwrap_or_default();
    if !held.eq_ignore_ascii_case(&entry.oid) {
        return Err(stale(format!(
            "Stash entry {index} changed after it was listed. Nothing was applied or dropped. \
             {STALE_STACK_HINT}"
        )));
    }
    let applied = apply_once(repo, &apply.args())?;
    let dropped = stash_once(repo, &drop.args()).map_err(|e| {
        e.wrap(|e| {
            format!(
                "The stash entry {} was applied but could not be dropped, so it is still on the \
                 stack: {e}",
                entry.oid
            )
        })
    })?;
    verify_dropped_entry(repo, action, &entry.oid, &dropped)?;
    Ok(format!("{applied}{dropped}"))
}

/// The object id git printed for the entry it just removed, from
/// `Dropped refs/stash@{0} (<oid>)` (printed by both `drop` and `pop`).
///
/// `None` when no line has that shape or the id is not a full object name.
/// Callers must treat that as "unverified", never as a match.
fn parse_dropped_oid(output: &str) -> Option<&str> {
    output.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("Dropped ")?;
        let inner = rest.strip_suffix(')')?.rsplit_once('(')?.1;
        (inner.len() >= 40 && validate_oid(inner).is_ok()).then_some(inner)
    })
}

/// Proves the entry git removed is the one the caller confirmed.
///
/// `repo_mutation_lock` fences only GitPulse writers, and `judge` is a sidecar
/// round trip, so an outside `git stash push` between the re-listing and the
/// index-addressed `drop`/`pop` shifts every index and removes a different
/// entry. Git names what it removed, so that is compared with `expected_oid`;
/// on a mismatch the removed entry is stored back and the call fails, naming
/// both ids. Output that cannot be parsed is a failure too: success is only
/// reported for an entry that was seen to be the confirmed one.
fn verify_dropped_entry(
    repo: &Path,
    action: StashAction,
    expected_oid: &str,
    output: &str,
) -> Result<(), CommandError> {
    let label = action.label();
    let Some(actual) = parse_dropped_oid(output) else {
        return Err(format!(
            "git stash {label} ran but its output did not name the entry it removed, so it \
             could not be checked against the confirmed entry {expected_oid}. Check `git stash \
             list`; if that entry is gone, `git stash store -m <message> {expected_oid}` \
             restores it. {STALE_STACK_HINT}"
        )
        .into());
    };
    if actual.eq_ignore_ascii_case(expected_oid) {
        return Ok(());
    }
    let message = git_text(repo, &["show", "-s", "--format=%s", actual])
        .map(|text| text.trim().to_string())
        .unwrap_or_default();
    // Not judged exactly as run: it only puts back what the judged command took
    // by mistake, and a refusal here would lose somebody's work.
    let restore = if message.is_empty() {
        stash_once(repo, &["stash", "store", actual])
    } else {
        stash_once(repo, &["stash", "store", "-m", &message, actual])
    };
    let outcome = match restore {
        Ok(_) => "that entry was restored to the stash stack".to_string(),
        Err(e) => format!(
            "restoring it failed ({}); `git stash store {actual}` brings it back",
            e.message()
        ),
    };
    let applied = if matches!(action, StashAction::Pop | StashAction::Branch) {
        format!(
            " The confirmed entry's changes WERE applied to the working tree, and {expected_oid} \
             is still on the stack."
        )
    } else {
        String::new()
    };
    Err(stale(format!(
        "git stash {label} removed {actual} instead of the confirmed entry {expected_oid}: \
         the stack changed after it was listed. {outcome}.{applied} {STALE_STACK_HINT}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(selector: &str, oid: &str, ts: &str, subject: &str) -> String {
        format!("{selector}\0{oid}\0{ts}\0{subject}")
    }

    #[test]
    fn parses_a_stack_newest_first_with_indices_that_match_selectors() {
        let raw = [
            record("stash@{0}", "aaaa1111", "1700000200", "On main: second"),
            record(
                "stash@{1}",
                "bbbb2222",
                "1700000100",
                "WIP on feature: abc123 first",
            ),
        ]
        .join("\0");
        let entries = parse_stash_list(&raw).entries;
        assert_eq!(entries.len(), 2);

        assert_eq!(entries[0].index, 0);
        assert_eq!(entries[0].selector, "stash@{0}");
        assert_eq!(entries[0].oid, "aaaa1111");
        assert_eq!(entries[0].branch.as_deref(), Some("main"));
        assert_eq!(entries[0].message, "second");
        assert_eq!(entries[0].timestamp, 1_700_000_200);

        assert_eq!(entries[1].index, 1);
        assert_eq!(entries[1].branch.as_deref(), Some("feature"));
        assert_eq!(entries[1].message, "abc123 first");
    }

    #[test]
    fn an_empty_stack_lists_as_empty_rather_than_erroring() {
        assert!(parse_stash_list("").entries.is_empty());
        assert!(parse_stash_list("\0").entries.is_empty());
    }

    #[test]
    fn a_truncated_trailing_record_is_dropped_not_filled_in() {
        // Half an entry addressed by index is the exact hazard this module
        // exists to prevent; a defaulted oid would defeat the staleness guard.
        let raw = format!(
            "{}\0{}",
            record("stash@{0}", "aaaa1111", "1700000200", "On main: kept"),
            "stash@{1}\0bbbb2222"
        );
        let entries = parse_stash_list(&raw).entries;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].oid, "aaaa1111");
    }

    #[test]
    fn subjects_without_a_recognized_prefix_keep_their_whole_text() {
        // Never invent a branch: attributing a stash to the wrong branch is
        // worse than showing none.
        let (branch, message) = split_subject("a message with: a colon in it");
        assert_eq!(branch, None);
        assert_eq!(message, "a message with: a colon in it");

        let (branch, message) = split_subject("On : empty branch");
        assert_eq!(branch, None);
        assert_eq!(message, "On : empty branch");
    }

    #[test]
    fn a_message_containing_a_colon_survives_branch_extraction() {
        let (branch, message) = split_subject("On main: fix: the parser: again");
        assert_eq!(branch.as_deref(), Some("main"));
        assert_eq!(message, "fix: the parser: again");
    }

    #[test]
    fn a_branch_name_with_slashes_is_preserved() {
        let (branch, message) = split_subject("On feature/auth/oauth2: half-done");
        assert_eq!(branch.as_deref(), Some("feature/auth/oauth2"));
        assert_eq!(message, "half-done");
    }

    #[test]
    fn an_unparseable_timestamp_reads_as_zero_rather_than_failing_the_listing() {
        let raw = record("stash@{0}", "aaaa1111", "not-a-time", "On main: x");
        let entries = parse_stash_list(&raw).entries;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].timestamp, 0);
    }

    #[test]
    fn the_listing_is_bounded() {
        let raw: String = (0..MAX_STASH_ENTRIES + 50)
            .map(|i| record(&format!("stash@{{{i}}}"), "aaaa1111", "1", "On main: x"))
            .collect::<Vec<_>>()
            .join("\0");
        assert_eq!(parse_stash_list(&raw).entries.len(), MAX_STASH_ENTRIES);
    }

    const OID_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn the_oid_git_printed_is_parsed_from_drop_and_pop_output() {
        assert_eq!(
            parse_dropped_oid(&format!("Dropped refs/stash@{{0}} ({OID_A})\n")),
            Some(OID_A)
        );
        // `pop` prints the status of the restored tree before the drop line.
        let pop = format!("On branch main\nChanges not staged:\n\tmodified: a\nDropped refs/stash@{{2}} ({OID_A})\n");
        assert_eq!(parse_dropped_oid(&pop), Some(OID_A));
    }

    #[test]
    fn malformed_drop_output_is_not_a_match() {
        for raw in [
            "",
            "Dropped refs/stash@{0}\n",
            "Dropped refs/stash@{0} ()\n",
            "Dropped refs/stash@{0} (abc123)\n",
            "Dropped refs/stash@{0} (zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz)\n",
            "Dropped refs/stash@{0} (aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n",
            "dropped refs/stash@{0} (aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa)\n",
        ] {
            assert_eq!(parse_dropped_oid(raw), None, "{raw:?}");
        }
        let error = verify_dropped_entry(
            Path::new("."),
            StashAction::Drop,
            OID_A,
            "Gelöscht refs/stash@{0}\n",
        )
        .expect_err("unparseable output must fail closed");
        assert!(error.message().contains(OID_A), "{}", error.message());
    }

    mod real_git {
        use super::*;
        use crate::procguard::LockedSpawn;
        use std::process::Command;

        fn git(path: &Path, args: &[&str]) -> String {
            let mut command = Command::new("git");
            crate::test_support::pin_git(&mut command);
            let output = command
                .args(args)
                .current_dir(path)
                .env("GIT_AUTHOR_NAME", "GitPulse Test")
                .env("GIT_AUTHOR_EMAIL", "gitpulse@example.test")
                .env("GIT_COMMITTER_NAME", "GitPulse Test")
                .env("GIT_COMMITTER_EMAIL", "gitpulse@example.test")
                .output_locked()
                .expect("git should run");
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }

        fn stash_of(path: &Path, content: &str, message: &str) {
            std::fs::write(path.join("a.txt"), content).unwrap();
            git(path, &["stash", "push", "-m", message]);
        }

        /// Stack `[confirmed]`; an outside `git stash push` lands while the
        /// gate is judging, so `stash@{0}` is now someone else's work.
        fn raced_action(action: StashAction) -> (tempfile::TempDir, String, String, CommandError) {
            let dir = tempfile::tempdir().expect("temp repo");
            let path = dir.path();
            git(path, &["init", "-b", "main"]);
            crate::test_support::trust_repo(path);
            std::fs::write(path.join("a.txt"), "base").unwrap();
            git(path, &["add", "a.txt"]);
            git(path, &["commit", "-m", "base"]);
            stash_of(path, "confirmed", "confirmed work");
            let confirmed = git(path, &["rev-parse", "refs/stash"]);

            let repo = path.to_str().unwrap();
            let intruder = std::cell::RefCell::new(String::new());
            let error = run_action_with(repo, action, 0, &confirmed, |_: &GateArgv<'_>| {
                // One push, although a pop asks the gate twice. Two pushes of
                // the same work are one entry only when both land in the same
                // second, so a slow machine would count an extra one.
                if intruder.borrow().is_empty() {
                    stash_of(path, "intruder", "outside work");
                    *intruder.borrow_mut() = git(path, &["rev-parse", "refs/stash"]);
                }
                Ok(())
            })
            .expect_err("the dropped entry was not the confirmed one");
            (dir, confirmed, intruder.into_inner(), error)
        }

        #[test]
        fn a_stash_pushed_during_the_gate_does_not_cost_the_user_either_entry() {
            let (dir, confirmed, intruder, error) = raced_action(StashAction::Drop);
            let message = error.message();
            assert!(
                message.contains(&intruder),
                "actual oid reported: {message}"
            );
            assert!(
                message.contains(&confirmed),
                "expected oid reported: {message}"
            );
            assert!(message.contains("restored"), "{message}");

            let listed = list(dir.path().to_str().unwrap()).unwrap().entries;
            let oids: Vec<&str> = listed.iter().map(|e| e.oid.as_str()).collect();
            assert_eq!(oids, vec![intruder.as_str(), confirmed.as_str()]);
            assert_eq!(
                listed[0].message, "outside work",
                "restored with its message"
            );
        }

        #[test]
        fn a_raced_pop_is_reported_and_the_popped_entry_restored() {
            let (dir, confirmed, intruder, error) = raced_action(StashAction::Pop);
            assert!(error.message().contains("applied"), "{}", error.message());
            let listed = list(dir.path().to_str().unwrap()).unwrap().entries;
            let oids: Vec<&str> = listed.iter().map(|e| e.oid.as_str()).collect();
            assert_eq!(oids, vec![intruder.as_str(), confirmed.as_str()]);
        }

        /// A repository with one committed file `a.txt` ("base") and no stash.
        fn repo_with_base() -> tempfile::TempDir {
            let dir = tempfile::tempdir().expect("temp repo");
            let path = dir.path();
            git(path, &["init", "-b", "main"]);
            crate::test_support::trust_repo(path);
            std::fs::write(path.join("a.txt"), "base").unwrap();
            git(path, &["add", "a.txt"]);
            git(path, &["commit", "-m", "base"]);
            dir
        }

        fn oids(path: &Path) -> Vec<String> {
            list(path.to_str().unwrap())
                .unwrap()
                .entries
                .into_iter()
                .map(|e| e.oid)
                .collect()
        }

        fn act(
            path: &Path,
            action: StashAction,
            options: &StashActionOptions,
        ) -> Result<(Vec<String>, String), CommandError> {
            let oid = git(path, &["rev-parse", "refs/stash"]);
            let mut judged = Vec::new();
            let repo = path.to_str().unwrap();
            run_action_with_options(repo, action, 0, &oid, options, |argv| {
                judged.push(argv.join(" "));
                Ok(())
            })
            .map(|((), output)| (judged, output))
        }

        /// `a.txt` staged as "staged" and then edited to "edited", both stashed.
        fn split_stash() -> tempfile::TempDir {
            let dir = repo_with_base();
            let path = dir.path();
            std::fs::write(path.join("a.txt"), "staged").unwrap();
            git(path, &["add", "a.txt"]);
            stash_of(path, "edited", "split");
            dir
        }

        #[test]
        fn the_staged_split_comes_back_only_where_it_was_asked_for() {
            for action in [StashAction::Apply, StashAction::Pop] {
                for (restore_index, staged) in [(true, "staged"), (false, "base")] {
                    let dir = split_stash();
                    let path = dir.path();
                    let oid = git(path, &["rev-parse", "refs/stash"]);
                    let options = StashActionOptions {
                        restore_index,
                        ..Default::default()
                    };
                    let (judged, _) = act(path, action, &options).unwrap();
                    let flag = if restore_index { "--index " } else { "" };
                    assert_eq!(judged[0], format!("git stash apply {flag}{oid}"));
                    assert_eq!(git(path, &["show", ":a.txt"]), staged);
                    assert_eq!(std::fs::read(path.join("a.txt")).unwrap(), b"edited");
                    let kept = usize::from(action == StashAction::Apply);
                    assert_eq!(oids(path).len(), kept);
                }
            }
        }

        #[test]
        fn a_stash_lists_every_file_and_each_reads_on_its_own() {
            let dir = repo_with_base();
            let path = dir.path();
            let repo = path.to_str().unwrap();
            let long = "one\ntwo\nthree\nfour\nfive\n";
            std::fs::write(path.join("old.txt"), long).unwrap();
            std::fs::write(path.join("gone.txt"), "gone\n").unwrap();
            git(path, &["add", "."]);
            git(path, &["commit", "-m", "more"]);
            std::fs::write(path.join("a.txt"), "base \nadded").unwrap();
            std::fs::remove_file(path.join("gone.txt")).unwrap();
            git(path, &["mv", "old.txt", "new.txt"]);
            std::fs::write(path.join("fresh [1].txt"), "fresh\n").unwrap();
            git(path, &["stash", "push", "-u", "-m", "mixed"]);
            let oid = git(path, &["rev-parse", "refs/stash"]);

            let listed = files(repo, &oid).unwrap();
            assert!(!listed.truncated);
            let names: BTreeSet<&str> = listed.files.iter().map(|f| f.path.as_str()).collect();
            let all = ["a.txt", "fresh [1].txt", "gone.txt", "new.txt"];
            assert_eq!(names, BTreeSet::from(all));
            let one = |file: &str, ignore| show_file(repo, &oid, file, ignore).unwrap().text;
            assert!(one("a.txt", false).contains("-base"));
            assert!(one("gone.txt", false).contains("-gone"));
            assert!(one("new.txt", false).contains("rename from old.txt"));
            assert!(one("fresh [1].txt", false).contains("+fresh"));
            for (file, other) in [("a.txt", "fresh"), ("fresh [1].txt", "a.txt")] {
                assert!(!one(file, false).contains(other), "{file}");
            }
            assert_eq!(one("absent.txt", false), "");
            assert!(!one("a.txt", true).contains("-base\n"));
            assert!(show_with_options(repo, &oid, true)
                .unwrap()
                .text
                .contains("+added"));
        }

        #[test]
        fn a_stash_without_untracked_files_reads_the_same_way() {
            let dir = split_stash();
            let path = dir.path();
            let repo = path.to_str().unwrap();
            let oid = git(path, &["rev-parse", "refs/stash"]);
            assert_eq!(files(repo, &oid).unwrap().files.len(), 1);
            let file = |name| show_file(repo, &oid, name, false);
            assert!(file("a.txt").unwrap().text.contains("+edited"));
            assert_eq!(file("absent.txt").unwrap().text, "");
            assert!(file("../outside.txt").is_err());
            let missing = "deadbeef".repeat(5);
            assert!(files(repo, &missing).is_err());
            assert!(show_file(repo, &missing, "a.txt", false).is_err());
            assert!(files(repo, "--stat").is_err());
        }

        #[test]
        fn a_file_past_the_size_limit_of_the_whole_patch_can_still_be_read() {
            let dir = repo_with_base();
            let path = dir.path();
            let repo = path.to_str().unwrap();
            let line = format!("{}\n", "0123456789abcdef".repeat(64));
            let lines = crate::engine::budget::MAX_DIFF_BYTES / line.len() + 1;
            std::fs::write(path.join("a.txt"), line.repeat(lines)).unwrap();
            std::fs::write(path.join("zz.txt"), "past the end\n").unwrap();
            git(path, &["add", "."]);
            git(path, &["stash", "push", "-m", "large"]);
            let oid = git(path, &["rev-parse", "refs/stash"]);

            let whole = show(repo, &oid).unwrap();
            assert!(whole.truncated && !whole.text.contains("past the end"));
            let listed = files(repo, &oid).unwrap();
            assert!(listed.files.iter().any(|f| f.path == "zz.txt"));
            let last = show_file(repo, &oid, "zz.txt", false).unwrap();
            assert!(!last.truncated && last.text.contains("+past the end"));
        }

        fn named(name: &str) -> StashActionOptions {
            StashActionOptions {
                branch_name: Some(name.to_string()),
                ..Default::default()
            }
        }

        #[test]
        fn a_branch_rescues_an_entry_that_no_longer_applies() {
            let dir = split_stash();
            let path = dir.path();
            let base = git(path, &["rev-parse", "HEAD"]);
            let oid = git(path, &["rev-parse", "refs/stash"]);
            std::fs::write(path.join("a.txt"), "moved on").unwrap();
            git(path, &["commit", "-am", "in the way"]);
            assert!(act(path, StashAction::Pop, &Default::default()).is_err());
            git(path, &["reset", "--hard", "HEAD"]);

            let (judged, _) = act(path, StashAction::Branch, &named("rescue")).unwrap();
            assert_eq!(
                judged,
                vec![
                    format!("git stash branch rescue {oid}"),
                    "git stash drop stash@{0}".to_string(),
                ]
            );
            assert_eq!(git(path, &["branch", "--show-current"]), "rescue");
            assert_eq!(git(path, &["rev-parse", "HEAD"]), base);
            assert_eq!(git(path, &["show", ":a.txt"]), "staged");
            assert_eq!(std::fs::read(path.join("a.txt")).unwrap(), b"edited");
            assert!(oids(path).is_empty());
        }

        #[test]
        fn a_branch_is_refused_before_anything_changes_when_its_name_will_not_do() {
            let dir = split_stash();
            let path = dir.path();
            let mut options = ["main", "", "-b", "a..b", "refs/heads/x", "a b"].map(named);
            options[1].branch_name = None;
            for options in &options {
                assert!(
                    act(path, StashAction::Branch, options).is_err(),
                    "{options:?}"
                );
                assert_eq!(git(path, &["branch", "--show-current"]), "main");
                assert_eq!(oids(path).len(), 1);
            }
        }

        #[test]
        fn a_branch_that_could_not_take_the_entry_says_where_the_person_is() {
            let dir = repo_with_base();
            let path = dir.path();
            std::fs::write(path.join("new.txt"), "stashed").unwrap();
            git(path, &["stash", "push", "-u", "-m", "new file"]);
            std::fs::write(path.join("new.txt"), "in the way").unwrap();
            let error = act(path, StashAction::Branch, &named("rescue")).unwrap_err();
            let text = error.message();
            assert!(
                text.contains("'rescue' was made and is checked out"),
                "{text}"
            );
            assert_eq!(oids(path).len(), 1, "the entry stays");
            assert_eq!(std::fs::read(path.join("new.txt")).unwrap(), b"in the way");
        }

        /// The old stack record is cleared last, so its failure must neither
        /// read as a stash that was not restored nor hide one that was not.
        #[test]
        fn a_stack_record_that_cannot_be_cleared_does_not_hide_the_entry() {
            for blocked in [false, true] {
                let dir = repo_with_base();
                let path = dir.path();
                std::fs::write(path.join("new.txt"), "stashed").unwrap();
                git(path, &["stash", "push", "-u", "-m", "new file"]);
                if blocked {
                    std::fs::write(path.join("new.txt"), "in the way").unwrap();
                }
                std::fs::create_dir_all(path.join(".git/gitpulse/stacks.json")).unwrap();
                let error = act(path, StashAction::Branch, &named("rescue")).unwrap_err();
                let text = error.message();
                assert!(
                    text.contains("'rescue' was made and is checked out"),
                    "{text}"
                );
                assert_eq!(text.contains("restored and removed"), !blocked, "{text}");
                assert_eq!(oids(path).len(), usize::from(blocked));
            }
        }

        #[test]
        fn a_stash_pushed_while_a_branch_is_judged_is_not_the_one_restored() {
            let dir = split_stash();
            let path = dir.path();
            let oid = git(path, &["rev-parse", "refs/stash"]);
            let mut pushed = false;
            let repo = path.to_str().unwrap();
            let error = run_action_with_options(
                repo,
                StashAction::Branch,
                0,
                &oid,
                &named("rescue"),
                |_| {
                    if !pushed {
                        pushed = true;
                        stash_of(path, "intruder", "outside work");
                    }
                    Ok(())
                },
            )
            .unwrap_err();
            assert_eq!(
                error,
                stale(error.message().to_string()),
                "a moved stack is typed"
            );
            assert_eq!(git(path, &["branch", "--show-current"]), "main");
            assert_eq!(oids(path).len(), 2);
        }

        // ---- moved from the adversary review ----

        #[test]
        fn two_intruder_pushes_cost_the_user_nothing() {
            let dir = repo_with_base();
            let path = dir.path();
            stash_of(path, "confirmed", "confirmed work");
            let confirmed = git(path, &["rev-parse", "refs/stash"]);
            let seen = std::cell::RefCell::new(Vec::new());
            let error = run_action_with(
                path.to_str().unwrap(),
                StashAction::Drop,
                0,
                &confirmed,
                |_| {
                    stash_of(path, "one", "intruder one");
                    seen.borrow_mut()
                        .push(git(path, &["rev-parse", "refs/stash"]));
                    stash_of(path, "two", "intruder two");
                    seen.borrow_mut()
                        .push(git(path, &["rev-parse", "refs/stash"]));
                    Ok(())
                },
            )
            .unwrap_err();
            assert!(error.message().contains("restored"), "{}", error.message());
            let seen = seen.into_inner();
            assert_eq!(
                oids(path),
                vec![seen[1].clone(), seen[0].clone(), confirmed]
            );
        }

        #[test]
        fn an_outsider_dropping_the_confirmed_entry_does_not_drop_the_next_one() {
            let dir = repo_with_base();
            let path = dir.path();
            stash_of(path, "older", "older work");
            let older = git(path, &["rev-parse", "refs/stash"]);
            stash_of(path, "confirmed", "confirmed work");
            let confirmed = git(path, &["rev-parse", "refs/stash"]);
            let result = run_action_with(
                path.to_str().unwrap(),
                StashAction::Drop,
                0,
                &confirmed,
                |_| {
                    git(path, &["stash", "drop"]);
                    Ok(())
                },
            );
            assert!(result.is_err(), "the confirmed entry was already gone");
            assert_eq!(oids(path), vec![older], "the next entry must survive");
        }

        #[test]
        fn an_outsider_dropping_the_only_entry_is_an_error_not_a_success() {
            let dir = repo_with_base();
            let path = dir.path();
            stash_of(path, "confirmed", "confirmed work");
            let confirmed = git(path, &["rev-parse", "refs/stash"]);
            let result = run_action_with(
                path.to_str().unwrap(),
                StashAction::Drop,
                0,
                &confirmed,
                |_| {
                    git(path, &["stash", "drop"]);
                    Ok(())
                },
            );
            assert!(result.is_err());
            assert!(oids(path).is_empty());
        }

        #[test]
        fn a_dash_and_newline_message_survives_the_restore() {
            let dir = repo_with_base();
            let path = dir.path();
            stash_of(path, "confirmed", "confirmed work");
            let confirmed = git(path, &["rev-parse", "refs/stash"]);
            let seen = std::cell::RefCell::new(String::new());
            let _ = run_action_with(
                path.to_str().unwrap(),
                StashAction::Drop,
                0,
                &confirmed,
                |_| {
                    stash_of(path, "x", "-rf weird\nsecond line");
                    *seen.borrow_mut() = git(path, &["rev-parse", "refs/stash"]);
                    Ok(())
                },
            )
            .unwrap_err();
            let listed = list(path.to_str().unwrap()).unwrap().entries;
            assert_eq!(listed[0].oid, seen.into_inner());
            assert!(
                listed[0].message.starts_with("-rf weird"),
                "{:?}",
                listed[0].message
            );
        }

        /// `git stash pop stash@{0}` applies whatever sits at index 0 before the
        /// oid is compared. A raced pop must leave the working tree as it was.
        #[test]
        fn a_raced_pop_leaves_the_working_tree_untouched() {
            let dir = repo_with_base();
            let path = dir.path();
            std::fs::write(path.join("a.txt"), "confirmed").unwrap();
            git(path, &["stash", "push", "-m", "confirmed work"]);
            let confirmed = git(path, &["rev-parse", "refs/stash"]);
            let error = run_action_with(
                path.to_str().unwrap(),
                StashAction::Pop,
                0,
                &confirmed,
                |_| {
                    std::fs::write(path.join("a.txt"), "intruder").unwrap();
                    git(path, &["stash", "push", "-m", "outside work"]);
                    Ok(())
                },
            )
            .unwrap_err();
            assert!(error.message().contains("applied"), "{}", error.message());
            let on_disk = std::fs::read_to_string(path.join("a.txt")).unwrap();
            let status = git(path, &["status", "--porcelain"]);
            assert_eq!(
                (on_disk.as_str(), status.as_str()),
                ("base", ""),
                "the failed pop left the foreign entry's changes in the working tree"
            );
        }

        /// A pop applies the confirmed entry by object id, so it cannot apply
        /// another one, and a conflict drops nothing (as `git stash pop` does).
        #[test]
        fn a_pop_that_conflicts_applies_nothing_wrong_and_drops_nothing() {
            let dir = repo_with_base();
            let path = dir.path();
            stash_of(path, "confirmed", "confirmed work");
            let confirmed = git(path, &["rev-parse", "refs/stash"]);
            std::fs::write(path.join("a.txt"), "uncommitted local edit").unwrap();
            let result = run_action_with(
                path.to_str().unwrap(),
                StashAction::Pop,
                0,
                &confirmed,
                |_| Ok(()),
            );
            assert!(result.is_err(), "apply over a dirty file must fail");
            assert_eq!(oids(path), vec![confirmed], "nothing was dropped");
        }

        /// The mismatch after `apply` succeeded (the stack moved between the
        /// re-check and the drop): the dropped entry is stored back and the error
        /// says the confirmed changes WERE applied.
        #[test]
        fn a_pop_whose_drop_hits_another_entry_restores_it_and_says_what_was_applied() {
            let dir = repo_with_base();
            let path = dir.path();
            stash_of(path, "confirmed", "confirmed work");
            let confirmed = git(path, &["rev-parse", "refs/stash"]);
            stash_of(path, "intruder", "outside work");
            let intruder = git(path, &["rev-parse", "refs/stash"]);
            let dropped = git(path, &["stash", "drop"]);
            let error = verify_dropped_entry(path, StashAction::Pop, &confirmed, &dropped)
                .expect_err("the intruder was dropped, not the confirmed entry");
            let message = error.message();
            assert!(message.contains("WERE applied"), "{message}");
            assert!(
                message.contains(&intruder) && message.contains(&confirmed),
                "{message}"
            );
            assert_eq!(oids(path), vec![intruder, confirmed]);
        }

        /// A pop is two commands, and both are asked about before the first.
        #[test]
        fn a_pop_runs_the_two_lines_that_were_judged() {
            let dir = repo_with_base();
            let path = dir.path();
            stash_of(path, "mine", "mine");
            let oid = git(path, &["rev-parse", "refs/stash"]);
            let repo = path.to_str().unwrap();
            let mut asked = 0;
            run_action_with(repo, StashAction::Pop, 0, &oid, |_| {
                asked += 1;
                if asked == 2 {
                    Err("no".into())
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
            assert_eq!(
                std::fs::read_to_string(path.join("a.txt")).unwrap(),
                "base",
                "applied although the second line was refused"
            );

            let (popped, seen) = crate::harness::same_folder::during(|| {
                run_action_with(repo, StashAction::Pop, 0, &oid, |argv| {
                    crate::harness::same_folder::allowed(&argv.full()[1..]);
                    Ok(())
                })
            });
            popped.unwrap();
            seen.assert_only_what_was_allowed_ran();
            assert_eq!(
                seen.allowed,
                [
                    format!("stash apply {oid}"),
                    "stash drop stash@{0}".to_string()
                ]
            );
            assert!(oids(path).is_empty());
        }

        #[test]
        fn an_unraced_drop_still_succeeds() {
            let dir = tempfile::tempdir().expect("temp repo");
            let path = dir.path();
            git(path, &["init", "-b", "main"]);
            crate::test_support::trust_repo(path);
            std::fs::write(path.join("a.txt"), "base").unwrap();
            git(path, &["add", "a.txt"]);
            git(path, &["commit", "-m", "base"]);
            stash_of(path, "mine", "mine");
            let oid = git(path, &["rev-parse", "refs/stash"]);
            let (_, output) = run_action_with(
                path.to_str().unwrap(),
                StashAction::Drop,
                0,
                &oid,
                |_: &GateArgv<'_>| Ok(()),
            )
            .expect("drop");
            assert!(output.contains(&oid), "{output}");
            assert!(list(path.to_str().unwrap()).unwrap().entries.is_empty());
        }

        #[test]
        fn op_log_stash_create_returns_none_when_clean_and_commit_without_touching_worktree_or_stash_list(
        ) {
            let dir = repo_with_base();
            let path = dir.path();
            let repo_str = path.to_str().unwrap();
            let cfg_before = std::fs::read(path.join(".git/config")).unwrap();

            assert_eq!(stash_create(repo_str).unwrap(), None);
            assert!(list(repo_str).unwrap().entries.is_empty());

            std::fs::write(path.join("a.txt"), "dirty tracked edit\n").unwrap();
            let oid = stash_create(repo_str)
                .unwrap()
                .expect("dirty working tree yields a stash-create commit");
            validate_oid(&oid).unwrap();
            assert_eq!(git(path, &["cat-file", "-t", &oid]), "commit");
            assert_eq!(
                std::fs::read_to_string(path.join("a.txt")).unwrap(),
                "dirty tracked edit\n",
                "working tree must remain untouched"
            );
            assert_eq!(git(path, &["status", "--porcelain"]), "M a.txt");
            assert!(
                list(repo_str).unwrap().entries.is_empty(),
                "git stash list must remain empty"
            );
            assert_eq!(
                std::fs::read(path.join(".git/config")).unwrap(),
                cfg_before,
                "stash_create must write no git config"
            );
        }

        #[test]
        fn fork_stash_create_and_apply_oid_preserves_staged_and_unstaged_without_touching_stash_stack(
        ) {
            let dir = repo_with_base();
            let path = dir.path();
            let repo_str = path.to_str().unwrap();

            // Pre-existing stash on the stack must remain intact and unshifted.
            stash_of(path, "keep.txt", "existing stash entry\n");
            let before_stack = oids(path);
            assert_eq!(before_stack.len(), 1);

            // Track a second file so we can test staged + unstaged edits together.
            std::fs::write(path.join("b.txt"), "base b\n").unwrap();
            git(path, &["add", "b.txt"]);
            git(path, &["commit", "-m", "add b"]);
            let head_oid = git(path, &["rev-parse", "HEAD"]);

            // Stage a change to `a.txt` and leave an unstaged edit to `b.txt`.
            std::fs::write(path.join("a.txt"), "staged edit\n").unwrap();
            git(path, &["add", "a.txt"]);
            std::fs::write(path.join("b.txt"), "unstaged edit\n").unwrap();
            let source_porcelain = git(path, &["status", "--porcelain"]);

            let mut gated_create: Vec<Vec<String>> = Vec::new();
            let oid = stash_create_with_gate(repo_str, &mut |args| {
                gated_create.push(args.iter().map(|s| (*s).to_string()).collect());
                Ok(())
            })
            .expect("stash create")
            .expect("dirty worktree returns stash oid");
            assert_eq!(gated_create, vec![vec!["stash", "create"]]);
            assert_eq!(oids(path), before_stack, "refs/stash must remain unchanged");
            assert_eq!(
                git(path, &["status", "--porcelain"]),
                source_porcelain,
                "source working tree and index must stay untouched"
            );

            // Provision a linked worktree at the same HEAD and apply the stash oid.
            let fork_dir = tempfile::tempdir().expect("fork parent");
            let fork_path = fork_dir.path().join("fork");
            git(
                path,
                &[
                    "worktree",
                    "add",
                    "-b",
                    "fork-branch",
                    fork_path.to_str().unwrap(),
                    &head_oid,
                ],
            );
            crate::test_support::trust_repo(&fork_path);

            let mut gated_apply: Vec<Vec<String>> = Vec::new();
            apply_oid_with_gate(fork_path.to_str().unwrap(), &oid, &mut |args| {
                gated_apply.push(args.iter().map(|s| (*s).to_string()).collect());
                Ok(())
            })
            .expect("clean apply into fork");
            assert_eq!(
                gated_apply,
                vec![
                    vec!["stash", "apply", "--index", &oid],
                    vec!["reset", "--hard", "HEAD"],
                    vec!["clean", "-fd"],
                ]
            );
            assert_eq!(
                git(&fork_path, &["status", "--porcelain"]),
                source_porcelain,
                "fork must carry identical staged and unstaged porcelain"
            );
            assert_eq!(
                std::fs::read_to_string(fork_path.join("a.txt")).unwrap(),
                "staged edit\n"
            );
            assert_eq!(
                std::fs::read_to_string(fork_path.join("b.txt")).unwrap(),
                "unstaged edit\n"
            );
            assert_eq!(
                oids(path),
                before_stack,
                "source stash stack stays untouched"
            );
        }

        /// The gate is made for one repository, and these commands run in another
        /// checkout. Each is judged for the checkout it runs in, the rollback too.
        #[test]
        fn a_stash_is_judged_for_the_checkout_it_runs_in() {
            const ANCHOR: &str = "/the/repository/the/gate/was/made/for";
            let dir = repo_with_base();
            let path = dir.path();
            let base_oid = git(path, &["rev-parse", "HEAD"]);
            let same = |judged: &str, ran: &Path| {
                assert_eq!(
                    std::fs::canonicalize(judged).unwrap(),
                    std::fs::canonicalize(ran).unwrap()
                );
            };

            std::fs::write(path.join("a.txt"), "edit on a\n").unwrap();
            let refused = stash_create_with_gate(path.to_str().unwrap(), &mut |argv| {
                same(argv.root(ANCHOR).unwrap(), path);
                Err("refused by the fixture".into())
            })
            .expect_err("a refused snapshot is not made");
            assert_eq!(refused.message(), "refused by the fixture");
            let oid = stash_create(path.to_str().unwrap())
                .expect("stash create")
                .expect("stash oid");
            git(path, &["checkout", "--", "a.txt"]);

            let parent = tempfile::tempdir().expect("lane parent");
            let lane = parent.path().join("lane");
            let lane_str = lane.to_str().unwrap();
            git(
                path,
                &["worktree", "add", "-b", "lane", lane_str, &base_oid],
            );
            crate::test_support::trust_repo(&lane);
            std::fs::write(lane.join("a.txt"), "another edit\n").unwrap();
            git(&lane, &["add", "a.txt"]);
            git(&lane, &["commit", "-m", "diverge"]);

            let mut judged = Vec::new();
            apply_oid_with_gate(lane_str, &oid, &mut |argv| {
                same(argv.root(ANCHOR).unwrap(), &lane);
                judged.push(argv[0].to_string());
                Ok(())
            })
            .expect_err("the edits conflict");
            assert_eq!(judged, ["stash", "reset", "clean"]);
        }

        /// The way back is asked for before there is anything to undo.
        #[test]
        fn an_apply_that_conflicts_needs_nobody_to_undo_it() {
            let dir = repo_with_base();
            let path = dir.path();
            let repo = path.to_str().unwrap();
            std::fs::write(path.join("a.txt"), "carried\n").unwrap();
            let oid = stash_create(repo).unwrap().unwrap();
            git(path, &["checkout", "--", "a.txt"]);
            std::fs::write(path.join("a.txt"), "other\n").unwrap();
            git(path, &["commit", "-q", "-am", "diverge"]);
            let content = || std::fs::read_to_string(path.join("a.txt")).unwrap();

            for refused_at in 1..=3 {
                let mut asked = 0;
                apply_oid_with_gate(repo, &oid, &mut |_| {
                    asked += 1;
                    if asked == refused_at {
                        Err("Manvi is gone".into())
                    } else {
                        Ok(())
                    }
                })
                .unwrap_err();
                assert_eq!(asked, refused_at);
                assert_eq!(git(path, &["status", "--porcelain"]), "");
                assert_eq!(content(), "other\n");
            }

            // Nobody answers any more once git has written the conflict.
            let conflict = apply_oid_with_gate(repo, &oid, &mut |_| {
                if content() == "other\n" {
                    Ok(())
                } else {
                    Err("Manvi is gone".into())
                }
            })
            .unwrap_err();
            assert!(
                matches!(conflict, StashApplyError::Conflict(_)),
                "{conflict:?}"
            );
            assert_eq!(git(path, &["status", "--porcelain"]), "");
        }

        #[test]
        fn fork_stash_apply_oid_conflict_rolls_back_target_cleanly() {
            let dir = repo_with_base();
            let path = dir.path();
            let repo_str = path.to_str().unwrap();
            let base_oid = git(path, &["rev-parse", "HEAD"]);

            // Snapshot an edit to `a.txt` from base.
            std::fs::write(path.join("a.txt"), "fork edit on a\n").unwrap();
            let oid = stash_create(repo_str)
                .expect("stash create")
                .expect("stash oid");
            git(path, &["checkout", "--", "a.txt"]);

            // Fork worktree advances `a.txt` differently so applying `oid` conflicts.
            let fork_dir = tempfile::tempdir().expect("fork parent");
            let fork_path = fork_dir.path().join("fork-conflict");
            git(
                path,
                &[
                    "worktree",
                    "add",
                    "-b",
                    "conflict-branch",
                    fork_path.to_str().unwrap(),
                    &base_oid,
                ],
            );
            crate::test_support::trust_repo(&fork_path);
            std::fs::write(fork_path.join("a.txt"), "conflicting commit on a\n").unwrap();
            git(&fork_path, &["add", "a.txt"]);
            git(&fork_path, &["commit", "-m", "diverge"]);

            let mut gated: Vec<Vec<String>> = Vec::new();
            let err = apply_oid_with_gate(fork_path.to_str().unwrap(), &oid, &mut |args| {
                gated.push(args.iter().map(|s| (*s).to_string()).collect());
                Ok(())
            })
            .expect_err("conflicting apply must fail closed");
            assert!(
                matches!(err, StashApplyError::Conflict(_)),
                "expected Conflict variant, got {err:?}"
            );
            assert_eq!(
                git(
                    &fork_path,
                    &["status", "--porcelain", "--untracked-files=normal"]
                ),
                "",
                "target fork worktree must be left with empty porcelain after conflict"
            );
            assert_eq!(
                gated,
                vec![
                    vec!["stash", "apply", "--index", &oid],
                    vec!["reset", "--hard", "HEAD"],
                    vec!["clean", "-fd"],
                ]
            );
        }
    }

    #[test]
    fn apply_addresses_the_object_and_the_destructive_verbs_address_the_selector() {
        // `git stash drop <oid>` is rejected by git outright, so the verbs that
        // remove an entry must use the selector — which is only safe because
        // the selector is re-verified against the oid first.
        let plain = StashActionOptions::default();
        assert_eq!(
            action_argv(StashAction::Apply, "stash@{2}", "deadbeef", &plain),
            vec!["git", "stash", "apply", "deadbeef"]
        );
        assert_eq!(
            action_argv(StashAction::Pop, "stash@{2}", "deadbeef", &plain),
            vec!["git", "stash", "pop", "stash@{2}"]
        );
        assert_eq!(
            action_argv(StashAction::Drop, "stash@{2}", "deadbeef", &plain),
            vec!["git", "stash", "drop", "stash@{2}"]
        );
    }

    #[test]
    fn the_index_option_reaches_the_restoring_verbs_and_a_branch_is_made_from_the_object() {
        let options = StashActionOptions {
            restore_index: true,
            branch_name: Some("rescue".to_string()),
        };
        let argv = |action| action_argv(action, "stash@{2}", OID_A, &options);
        assert_eq!(
            argv(StashAction::Apply),
            vec!["git", "stash", "apply", "--index", OID_A]
        );
        assert_eq!(
            argv(StashAction::Pop),
            vec!["git", "stash", "pop", "--index", "stash@{2}"]
        );
        assert_eq!(
            argv(StashAction::Drop),
            vec!["git", "stash", "drop", "stash@{2}"]
        );
        let branch = argv(StashAction::Branch);
        assert_eq!(branch, vec!["git", "stash", "branch", "rescue", OID_A]);
        assert!(branch.vouched());
        assert!(!action_argv(
            StashAction::Branch,
            "stash@{2}",
            OID_A,
            &StashActionOptions::default()
        )
        .vouched());
    }
}

#[cfg(test)]
#[path = "stash_push_tests.rs"]
mod push_tests;

#[cfg(test)]
#[path = "stash_staged_tests.rs"]
mod staged_tests;

#[cfg(all(test, unix))]
#[path = "stash_autostash_tests.rs"]
mod autostash_tests;
