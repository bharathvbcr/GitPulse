// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Undoing a worktree a failed step has just made.
//!
//! The one helper for it. A new worktree is on disk, and in every other
//! process's listing, from the moment `git worktree add` returns, and what
//! follows (a fetch, a dependency install) can take minutes. So an undo:
//!
//! - acts only on a [`MadeWorktree`], which exists only because *this* call's
//!   add returned. Finding a worktree at the path afterwards proves nothing;
//! - never passes `--force`, so git keeps a worktree holding a modified or an
//!   untracked file;
//! - keeps one holding an *ignored* file Waylode did not put there, which git
//!   would delete without a word. Waylode's own copies are told apart by the
//!   record made as each was written, never by their names;
//! - never prunes: `git worktree prune` deletes the record of every worktree
//!   whose directory is away, such as one on an unmounted disk.
//!
//! What a `post_create` hook writes is not recorded: the hook is the
//! repository's program, and nothing separates its files from anybody else's.

use super::git_cli::{git_captured, git_text};
use super::worktree::{remove_worktree, remove_worktree_argv, WorktreeRemoval};
use crate::ipc_error::CommandError;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Files named in the reason a worktree is kept; the rest are counted.
const NAMED: usize = 5;

/// A worktree this call's `git worktree add` made, and what was put in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct MadeWorktree {
    pub(crate) path: String,
    /// The commit its branch was left at by the creation.
    tip: Option<String>,
    /// The target was an empty directory somebody else made: an undo gives it
    /// back.
    found_dir: bool,
    placed: Vec<Placed>,
}

/// A file, or a directory and everything in it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Placed {
    /// Relative to the worktree, with `/` separators.
    path: String,
    /// When the writing of it was done, in nanoseconds since the epoch. A file
    /// changed later is somebody's. `None` for a machine store (DevMap's
    /// index), which its own tools go on writing and nobody works in.
    until: Option<u64>,
}

pub(crate) fn now_ns() -> u64 {
    ns(SystemTime::now())
}

fn ns(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |since| {
        u64::try_from(since.as_nanos()).unwrap_or(u64::MAX)
    })
}

/// When the file, or its metadata, last changed. On Unix that is `ctime`,
/// which a tool cannot set back the way it can `mtime`.
fn changed_ns(meta: &std::fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let nanos = i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec());
        u64::try_from(nanos).unwrap_or(u64::MAX)
    }
    #[cfg(not(unix))]
    {
        // Unreadable is "changed just now": the file is then kept.
        let modified = meta.modified().map_or(u64::MAX, ns);
        let created = meta.created().map_or(u64::MAX, ns);
        modified.max(created)
    }
}

impl MadeWorktree {
    pub(crate) fn new(path: &str, found_dir: bool) -> Self {
        Self {
            path: path.to_string(),
            found_dir,
            ..Self::default()
        }
    }

    /// Records that `path` (relative to the worktree) was written, and was
    /// finished at `until`.
    pub(crate) fn place(&mut self, path: impl Into<String>, until: u64) {
        self.placed.push(Placed {
            path: path.into(),
            until: Some(until),
        });
    }

    /// Records the DevMap store seeding wrote, or began to.
    pub(crate) fn place_devmap(&mut self) {
        let root = self.path.clone();
        let worktree = Path::new(&root);
        let until = now_ns();
        let store = devmap_query::paths::state_dir(worktree).join("codeintel");
        let relative = |path: &Path| {
            path.strip_prefix(worktree)
                .ok()
                .and_then(Path::to_str)
                .map(|path| path.replace('\\', "/"))
        };
        if let Some(path) = relative(&store) {
            self.placed.push(Placed { path, until: None });
        }
        for artifact in [
            devmap_query::paths::repo_map_path(worktree),
            devmap_query::paths::code_graph_path(worktree),
            devmap_query::paths::compact_code_graph_path(worktree),
        ] {
            if let Some(path) = relative(&artifact) {
                self.place(path, until);
            }
        }
    }

    /// Reads where the branch stands, at the end of the creation.
    pub(crate) fn note_tip(&mut self) {
        self.tip = git_text(Path::new(&self.path), &["rev-parse", "--verify", "HEAD"])
            .ok()
            .map(|oid| oid.trim().to_string());
    }

    fn put_there(&self, file: &str, changed: u64) -> bool {
        self.placed.iter().any(|placed| {
            let inside = file
                .strip_prefix(placed.path.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
            inside && placed.until.is_none_or(|until| changed <= until)
        })
    }

    /// The ignored files in the worktree that Waylode did not put there, or
    /// has not been the last to change.
    fn foreign_ignored(&self) -> Result<Vec<String>, CommandError> {
        let worktree = Path::new(&self.path);
        let run = git_captured(
            worktree,
            &[
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "-z",
            ],
        )?;
        if !run.success {
            return Err(CommandError::plain("git ls-files failed"));
        }
        let mut foreign = Vec::new();
        for raw in run
            .stdout
            .split(|byte| *byte == 0)
            .filter(|r| !r.is_empty())
        {
            let name = String::from_utf8_lossy(raw).into_owned();
            // A name ending in `/` is a repository of its own, which git does
            // not list the inside of. A file that cannot be examined is not
            // known to be Waylode's.
            let ours = !name.ends_with('/')
                && std::fs::symlink_metadata(worktree.join(&name))
                    .is_ok_and(|meta| self.put_there(&name, changed_ns(&meta)));
            if !ours {
                foreign.push(name);
            }
        }
        Ok(foreign)
    }

    /// Whether `branch` still stands where the creation left it. Deleting one
    /// that moved deletes the commits somebody has made on it.
    pub(crate) fn branch_unmoved(&self, repo: &Path, branch: &str) -> Result<(), String> {
        let name = format!("refs/heads/{branch}");
        let now = git_text(repo, &["rev-parse", "--verify", &name])
            .map_err(|e| format!("it could not be read: {}", e.message()))?;
        if self.tip.as_deref() == Some(now.trim()) {
            Ok(())
        } else {
            Err("it has commits Waylode did not make".to_string())
        }
    }
}

fn named(files: &[String]) -> String {
    let more = files.len().saturating_sub(NAMED);
    let shown = files[..files.len() - more].join(", ");
    if more == 0 {
        shown
    } else {
        format!("{shown} and {more} more")
    }
}

/// Removes the worktree `made` describes, or returns why it was kept.
///
/// `gate` judges the one command line, `git worktree remove <path>`, program
/// first. The files are looked at after it answers, since that can take a
/// while, and just before the removal.
pub(crate) fn undo_new_worktree(
    repo: &str,
    made: &MadeWorktree,
    gate: &mut dyn FnMut(&[&str]) -> Result<(), String>,
) -> Result<WorktreeRemoval, CommandError> {
    let argv = remove_worktree_argv(&made.path, false);
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    gate(&refs).map_err(|why| CommandError::plain(format!("removing it was refused: {why}")))?;
    let foreign = made.foreign_ignored().map_err(|error| {
        error.wrap(|why| format!("its ignored files could not be listed: {why}"))
    })?;
    if !foreign.is_empty() {
        return Err(CommandError::plain(format!(
            "it holds ignored files Waylode did not put there: {}",
            named(&foreign)
        )));
    }
    let removal = remove_worktree(repo, &made.path, false)?;
    if made.found_dir {
        let _ = std::fs::create_dir(&made.path);
    }
    Ok(removal)
}

/// What a half-checked-out worktree at `path` holds that is not simply missing
/// from it: files modified, untracked or ignored.
///
/// For the sparse add only, whose undo cannot be unforced: git counts every
/// file the checkout had not reached yet as a deletion, and refuses.
pub(crate) fn refuse_if_worked_in(path: &Path) -> Result<(), CommandError> {
    let run = git_captured(
        path,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--ignored",
            "--untracked-files=all",
            "--no-renames",
        ],
    )?;
    if !run.success {
        return Err(CommandError::plain("its files could not be listed"));
    }
    let held: Vec<String> = run
        .stdout
        .split(|byte| *byte == 0)
        .filter(|row| row.len() > 3 && !matches!(&row[..2], b"D " | b" D"))
        .map(|row| String::from_utf8_lossy(&row[3..]).into_owned())
        .collect();
    if held.is_empty() {
        Ok(())
    } else {
        Err(CommandError::plain(format!(
            "it holds files Waylode did not put there: {}",
            named(&held)
        )))
    }
}
