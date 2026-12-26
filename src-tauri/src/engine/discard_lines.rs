// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Discarding selected hunks or lines of one file, with a way back.
//!
//! [`discard`] takes the selected changes out of the working-tree file, and
//! [`undo`] runs the same patch the other way. Each runs only on the file as
//! it was then: a discard on the content its diff showed, an undo on the
//! content the discard left. Git applies a hunk wherever its lines match, so on
//! any other content it could change another copy of a repeated block.
//!
//! The patch is written to Git's object store before the file is touched. What
//! says which patch undoes what is in memory only: after a restart, or past
//! [`MAX_UNDO`] later discards, the lines are only in that object.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use crate::diff::{DiffLineType, FilePatch, PatchBuilder};
use crate::engine::git_cli::validate_repo;
use crate::engine::git_writer::{GitWriter, PatchDirection};
use crate::ipc_error::CommandError;

/// The most discards that can be undone at once, over all repositories.
const MAX_UNDO: usize = 64;

/// A discard that can still be undone.
#[derive(Debug, Clone)]
pub struct Undoable {
    token: String,
    repo: PathBuf,
    path: String,
    patch_oid: String,
    /// The file's content id as the discard left it; `None` when it could not
    /// be read, and then nothing says that the file is still that one.
    left: Option<String>,
}

impl Undoable {
    pub fn path(&self) -> &str {
        &self.path
    }
}

static UNDOABLE: Mutex<VecDeque<Undoable>> = Mutex::new(VecDeque::new());
static NEXT: AtomicU64 = AtomicU64::new(1);

fn undoable() -> MutexGuard<'static, VecDeque<Undoable>> {
    UNDOABLE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The file whose selected lines `file_patch` would discard, or why it can't.
pub fn target(file_patch: &FilePatch) -> Result<&str, CommandError> {
    PatchBuilder::validate_file_patch(file_patch)?;
    let path = file_patch.new_path.as_str();
    if file_patch.old_path != path || path == "/dev/null" {
        return Err(
            "Nothing was discarded: part of a new, deleted or renamed file can't be discarded. \
             Discard the whole file instead."
                .into(),
        );
    }
    // A removed line comes back from the diff's text, where a byte that is not
    // valid text has already been replaced.
    let unreadable = file_patch
        .hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .any(|line| {
            line.is_selected
                && line.line_type == DiffLineType::Deletion
                && line.content.contains('\u{FFFD}')
        });
    if unreadable {
        return Err(format!(
            "Nothing was discarded: a removed line of {path} isn't valid text, so it can't be \
             put back as it was."
        )
        .into());
    }
    Ok(path)
}

/// Takes the selected changes out of the file, if its content is still the one
/// the diff showed as `worktree_id`. Returns the token that undoes it.
pub fn discard(
    repo_path: &str,
    file_patch: &FilePatch,
    worktree_id: &str,
) -> Result<String, CommandError> {
    let path = target(file_patch)?.to_string();
    let repo = validate_repo(repo_path)?;
    let patch = PatchBuilder::build_selective_patch(file_patch, false);
    let patch_oid = GitWriter::store_discard_patch(repo_path, &patch)?;
    let left = GitWriter::apply_patch_to_worktree(
        repo_path,
        &path,
        &patch,
        worktree_id,
        PatchDirection::Forward,
    )?;
    let token = format!("{patch_oid}:{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let mut undoable = undoable();
    undoable.push_back(Undoable {
        token: token.clone(),
        repo,
        path,
        patch_oid,
        left,
    });
    while undoable.len() > MAX_UNDO {
        undoable.pop_front();
    }
    Ok(token)
}

/// The discard that `token` names, if it was made in this repository.
pub fn find(repo_path: &str, token: &str) -> Result<Undoable, CommandError> {
    let repo = validate_repo(repo_path)?;
    undoable()
        .iter()
        .find(|entry| entry.token == token && entry.repo == repo)
        .cloned()
        .ok_or_else(|| "This discard can no longer be undone here.".into())
}

/// Puts the discarded lines back. A refusal changes nothing and keeps the
/// discard undoable, as the file may be put back to what the discard left.
pub fn undo(repo_path: &str, entry: &Undoable) -> Result<(), CommandError> {
    let patch = GitWriter::read_discard_patch(repo_path, &entry.patch_oid)?;
    GitWriter::apply_patch_to_worktree(
        repo_path,
        &entry.path,
        &patch,
        entry.left.as_deref().unwrap_or_default(),
        PatchDirection::Reverse,
    )
    .map_err(|error| {
        error.wrap(|why| {
            format!(
                "{why} The discarded lines are still in Git for a while: \
                 git cat-file -p {}",
                entry.patch_oid
            )
        })
    })?;
    undoable().retain(|other| other.token != entry.token);
    Ok(())
}

#[cfg(test)]
#[path = "discard_lines_tests.rs"]
mod tests;
