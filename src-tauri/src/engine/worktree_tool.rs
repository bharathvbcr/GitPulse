// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A new worktree for the `waylode-worktree` command line.
//!
//! A person or an agent may run that tool, and it cannot tell which, so it is
//! treated as an agent. It is a crate of its own, and what it gets from here is
//! a finished worktree: [`create_worktree`] chooses the place, has the command
//! judged and runs it. No route, mark or verdict leaves this module.

use super::cow_clone::CacheSelection;
use super::git_writer::validate_ref_name;
use super::worktree::{
    add_sparse_worktree_zero_copy, add_worktree, add_worktree_argv, add_worktree_with_devmap,
    resolve_worktree_path_for_branch, DevmapMode, DevmapOutcome,
};
use crate::harness::host_route::{CommandLineRoute, HostRoute};
use crate::harness::GateArgv;
use crate::ipc_error::CommandError;
use std::path::Path;

const CHOSEN_PLACE: &str =
    "Waylode vouches for a new worktree only in its own place, next to the repository. Leave out \
     --target.";

const LOOSE_BASE: &str =
    "Waylode vouches for this command only when --base names a branch, a tag or a commit. Give \
     one of those.";

const TOOLS_OFF: &str =
    "The worktree tools are turned off (\"mcp\": {\"worktrees\": false} in tools.json), so Waylode \
     does not vouch for this command. Turning them on again is up to the person, who can also \
     create the worktree in the Waylode app.";

const TOOLS_UNREADABLE: &str =
    "Waylode could not read tools.json, which says whether the worktree tools are on, so it does \
     not vouch for this command. The person can repair the file, or create the worktree in the Waylode \
     app.";

/// Proof that the command line asked for a new worktree. Only this module makes
/// one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CommandLineCreate(());

#[cfg(test)]
pub(crate) fn command_line_create_for_tests() -> CommandLineCreate {
    CommandLineCreate(())
}

/// The worktree to make.
#[derive(Debug, Clone, Copy)]
pub struct NewWorktree<'a> {
    pub repo: &'a str,
    /// The branch to create with it.
    pub branch: &'a str,
    pub base: Option<&'a str>,
    /// `None` for Waylode's own place, which is the only one it vouches for.
    pub target: Option<&'a str>,
    pub contents: Contents<'a>,
}

/// What goes into it besides the checkout.
#[derive(Debug, Clone, Copy)]
pub enum Contents<'a> {
    Nothing,
    /// Only the folders `scope` needs, on a shared DevMap store.
    Sparse {
        scope: &'a [String],
        share_caches: bool,
    },
    /// Build caches when asked for, a DevMap store as `devmap` says, and the
    /// repository's approved `post_create` hooks. What the `waylode-worktree`
    /// command line makes.
    Seeded {
        share_caches: bool,
        devmap: DevmapMode,
    },
    /// For a delegated thread: the build caches, a DevMap store as `devmap`
    /// says, the repository's approved `post_create` hooks, and of the files
    /// `.worktreeinclude` names all but agents' settings.
    Delegated {
        devmap: DevmapMode,
    },
}

/// The worktree that was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    pub path: String,
    pub devmap: DevmapOutcome,
    pub zero_copy_devmap: bool,
    pub sparse_cone: Option<Vec<String>>,
    /// The worktree is there, but an approved `post_create` hook failed in it.
    pub hook_error: Option<String>,
}

/// Makes `asked`, once the command gate has allowed it. A refusal leaves no
/// worktree and no branch behind.
pub fn create_worktree(asked: &NewWorktree<'_>) -> Result<Made, CommandError> {
    let NewWorktree {
        repo, branch, base, ..
    } = *asked;
    crate::repository_trust::require(Path::new(repo))?;
    validate_ref_name(branch)?;
    let target = resolve_worktree_path_for_branch(repo, branch, asked.target)?;
    let target = target
        .to_str()
        .ok_or_else(|| CommandError::plain("target worktree path is not valid UTF-8"))?;
    let route = route_for(asked);
    let add = add_worktree_argv(target, Some(branch), base, false);
    route
        .guard(repo, &add.line())
        .map_err(CommandError::plain)?;
    match asked.contents {
        Contents::Nothing => {
            add_worktree(repo, target, Some(branch), base, false).map(|path| Made {
                path,
                devmap: DevmapOutcome::NotRequested,
                zero_copy_devmap: false,
                sparse_cone: None,
                hook_error: None,
            })
        }
        Contents::Sparse {
            scope,
            share_caches,
        } => {
            let mut gate = |args: &GateArgv<'_>| {
                route
                    .guard(repo, args)
                    .map(|_| ())
                    .map_err(CommandError::plain)
            };
            add_sparse_worktree_zero_copy(
                repo,
                target,
                branch,
                base,
                scope,
                share_caches,
                &mut gate,
            )
            .map(|made| Made {
                path: made.path,
                devmap: made.devmap,
                zero_copy_devmap: made.zero_copy_devmap,
                sparse_cone: Some(made.materialized_cone_dirs),
                hook_error: None,
            })
        }
        Contents::Seeded {
            share_caches,
            devmap,
        } => {
            let caches = CacheSelection::for_new_worktree();
            add_worktree_with_devmap(
                repo,
                target,
                Some(branch),
                base,
                false,
                share_caches.then_some(&caches),
                true,
                devmap,
            )
            .map(|made| Made {
                path: made.path,
                devmap: made.devmap,
                zero_copy_devmap: false,
                sparse_cone: None,
                hook_error: made.hook_error,
            })
        }
        Contents::Delegated { devmap } => {
            let caches = CacheSelection {
                without_agent_settings: true,
                ..CacheSelection::for_new_worktree()
            };
            add_worktree_with_devmap(
                repo,
                target,
                Some(branch),
                base,
                false,
                Some(&caches),
                true,
                devmap,
            )
            .map(|made| Made {
                path: made.path,
                devmap: made.devmap,
                zero_copy_devmap: false,
                sparse_cone: None,
                hook_error: made.hook_error,
            })
        }
    }
}

/// The marked route for a place and a base Waylode checks itself, while the
/// person has the worktree tools on; otherwise the line is judged as anyone's
/// is, and a refusal says why.
fn route_for(asked: &NewWorktree<'_>) -> HostRoute {
    if asked.target.is_some() {
        return HostRoute::PersonsOwn(CHOSEN_PLACE);
    }
    if asked
        .base
        .is_some_and(|base| validate_ref_name(base).is_err())
    {
        return HostRoute::PersonsOwn(LOOSE_BASE);
    }
    match crate::tool_config::worktree_tools_on() {
        Ok(true) => HostRoute::CommandLine(CommandLineRoute::new(CommandLineCreate(()))),
        Ok(false) => HostRoute::PersonsOwn(TOOLS_OFF),
        Err(why) => {
            log::warn!("the worktree tools count as off for this command: {why}");
            HostRoute::PersonsOwn(TOOLS_UNREADABLE)
        }
    }
}

#[cfg(test)]
#[path = "worktree_tool_tests.rs"]
mod tests;
