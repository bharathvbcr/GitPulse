// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Why Waylode may remove a worktree when nobody is there to ask.
//!
//! By force for an agent's request, for one reason only: the same call made the
//! directory ([`CreatedWorktree`]). By force for a person's click also when
//! nothing in it changed since the merge ([`remove_unchanged`]). Without force,
//! on a timer, for one: Waylode made it, nothing in it is unsaved and its
//! branch is already integrated ([`IdleWorktree`]).
//!
//! The first reason is a value that carries the path and builds the command
//! from it, so the removal cannot name another one. A forced removal written
//! any other way is one an agent's request can never have marked
//! ([`super::host_route::AgentSafe`]).

use super::host_command::{GateArgv, HostCommand};
use super::policy::PolicyVerdict;
use crate::ipc_error::CommandError;
use std::path::Path;

/// Nothing was at this path when it was looked at. Taken before a worktree is
/// made there.
#[derive(Debug)]
pub(crate) struct Absent {
    path: String,
}

impl Absent {
    /// `None` when anything is there, even an empty directory, and when that
    /// could not be read: what is found is not what the caller makes.
    pub(crate) fn at(path: &str) -> Option<Self> {
        matches!(
            std::fs::symlink_metadata(path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound
        )
        .then(|| Self { path: path.into() })
    }

    /// The directory that is there now, which was not.
    pub(crate) fn created(self) -> Option<CreatedWorktree> {
        let made = dir_id(&self.path)?;
        Some(CreatedWorktree {
            path: self.path,
            made,
        })
    }
}

/// Which directory something is, whatever its path says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DirId {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    /// Its volume and number there. Not a time, which anyone can set.
    #[cfg(windows)]
    file: (u64, [u8; 16]),
}

/// Which directory is at `path`. `None` for anything else, a link to a
/// directory included.
fn dir_id(path: &str) -> Option<DirId> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let found = std::fs::symlink_metadata(path).ok()?;
        found.is_dir().then(|| DirId {
            device: found.dev(),
            inode: found.ino(),
        })
    }
    #[cfg(windows)]
    {
        let found = crate::fs_entry::pin_directory(Path::new(path)).ok()?;
        let file = crate::fs_entry::windows_file_identity(&found).ok()?;
        Some(DirId { file })
    }
}

/// A worktree this call made.
#[derive(Debug)]
pub(crate) struct CreatedWorktree {
    path: String,
    made: DirId,
}

impl CreatedWorktree {
    /// `git worktree remove --force` on that directory.
    pub(super) fn removal(&self) -> HostCommand {
        HostCommand::backed_removal(&self.path)
    }

    /// Removes that directory by force: `gate` judges the command, `last_look`
    /// may still keep it, and right before `run` it must be the very directory
    /// this call made. What ran in it since may have put a link there.
    pub(crate) fn remove(
        &self,
        gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
        last_look: impl FnOnce() -> Result<(), CommandError>,
        run: impl FnOnce(&HostCommand) -> Result<String, CommandError>,
    ) -> Result<(), CommandError> {
        let remove = self.removal();
        gate(&remove.args())?;
        last_look()?;
        if dir_id(&self.path) != Some(self.made) {
            return Err(CommandError::plain(
                "what is at that path now is not the directory that was made for this",
            ));
        }
        run(&remove).map(drop)
    }
}

/// Removes the worktree at `path` by force once `gate` allows it and
/// `unchanged` still holds. The check comes last, after a gate that can take
/// seconds. The caller holds the repository's mutation lock across the whole
/// call. Marked for a person's click only: the force is not backed.
pub(crate) fn remove_unchanged<T>(
    path: &str,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    unchanged: &dyn Fn() -> Result<(), CommandError>,
    remove: impl FnOnce() -> Result<T, CommandError>,
) -> Result<T, CommandError> {
    gate(&crate::engine::worktree::remove_worktree_argv(path, true).args())?;
    unchanged()?;
    remove()
}

/// What [`IdleWorktree::check`] found.
pub(crate) enum Idle {
    /// Waylode made it, it is clean, and its branch is integrated.
    Yes(IdleWorktree),
    /// It has unsaved or unintegrated work, or that could not be read. It is
    /// kept, whatever the gate would say.
    Busy(String),
    /// Nothing Waylode wrote says it made this worktree. Its removal is judged
    /// as anyone's is.
    NotOurs,
}

/// A worktree a timer may take back.
#[derive(Debug)]
pub(crate) struct IdleWorktree {
    path: String,
}

impl IdleWorktree {
    /// Whether the worktree at `path`, on `branch`, is one a timer may remove.
    /// The record is the one written into its private git directory when
    /// Waylode created it; a path or a branch name says nothing.
    pub(crate) fn check(repo_path: &str, path: &str) -> Idle {
        let Some(branch) = crate::engine::worktree::created_record(Path::new(path)) else {
            return Idle::NotOurs;
        };
        match crate::engine::worktree::user_changed_paths(path) {
            Ok((changed, false)) if changed.is_empty() => {}
            Ok(_) => return Idle::Busy("it has uncommitted changes".into()),
            Err(e) => {
                return Idle::Busy(format!("its status could not be read: {}", e.message()));
            }
        }
        let anchor = Path::new(repo_path);
        let base = match crate::engine::git_reader::compute_default_base(anchor).checked() {
            Ok(found) => found.base.map(|(name, _)| name),
            Err(e) => {
                return Idle::Busy(format!(
                    "the default branch could not be read: {}",
                    e.message()
                ));
            }
        };
        let Some(base) = base else {
            return Idle::Busy("there is no default branch to compare it with".into());
        };
        match crate::engine::worktree::verify_branch_integration(anchor, &branch, &base) {
            Ok(found) if found.is_integrated => Idle::Yes(Self { path: path.into() }),
            Ok(_) => Idle::Busy(format!("{branch} is not integrated into {base}")),
            Err(e) => Idle::Busy(format!(
                "whether {branch} is integrated could not be read: {}",
                e.message()
            )),
        }
    }

    /// `git worktree remove <path>`, never forced, judged as Waylode's own.
    pub(crate) fn guard(&self, repo_path: &str) -> Result<PolicyVerdict, String> {
        let remove = HostCommand::git(["worktree", "remove"]).path(&self.path);
        super::host_route::guard_idle(self, repo_path, &remove)
    }
}

#[cfg(test)]
#[path = "removal_tests.rs"]
mod tests;
