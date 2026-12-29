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

use super::git_cli::{git_captured_inner, git_text};
use super::process::MAX_OUTPUT_BYTES;
use super::worktree::{remove_made_worktree, remove_worktree_argv, WorktreeRemoval};
use super::worktree_hooks::HookCaller;
use crate::harness::HostCommand;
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
        self.foreign_ignored_within(MAX_OUTPUT_BYTES)
    }

    fn foreign_ignored_within(&self, cap: usize) -> Result<Vec<String>, CommandError> {
        let worktree = Path::new(&self.path);
        let listing = whole_listing(
            worktree,
            &[
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "-z",
            ],
            cap,
        )?;
        let mut foreign = Vec::new();
        for raw in listing.split(|byte| *byte == 0).filter(|r| !r.is_empty()) {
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
        match self.tip.as_deref() {
            Some(tip) if tip == now.trim() => Ok(()),
            Some(_) => Err("somebody has moved it since Waylode made it".to_string()),
            None => Err("the commit Waylode left it at could not be read".to_string()),
        }
    }
}

/// A git listing in full. One that failed or was cut short is an error: a file
/// it did not reach would be deleted unseen.
fn whole_listing(worktree: &Path, args: &[&str], cap: usize) -> Result<Vec<u8>, CommandError> {
    let run = git_captured_inner(worktree, args, None, cap)?;
    if !run.success || run.incomplete.is_some() {
        return Err(CommandError::plain(format!(
            "git {} did not list every file",
            args[0]
        )));
    }
    Ok(run.stdout)
}

fn named(files: &[String]) -> String {
    let more = files.len().saturating_sub(NAMED);
    let shown = files[..files.len().min(NAMED)].join(", ");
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
///
/// `new_branch` is the branch this call made too and deletes next. One that may
/// not be deleted keeps the worktree, so half of the pair is never left.
///
/// `caller` is who asked for the worktree that is undone. When the isolation level
/// keeps the `pre_remove` hook from running for them, the worktree still goes and
/// the removal says so: no hook of that request ran in it.
pub(crate) fn undo_new_worktree(
    repo: &str,
    made: &MadeWorktree,
    new_branch: Option<&str>,
    caller: HookCaller,
    gate: &mut dyn FnMut(&HostCommand) -> Result<(), String>,
) -> Result<WorktreeRemoval, CommandError> {
    if let Some(kept) = new_branch
        .and_then(|branch| crate::harness::branch_protection::lane_hold(Path::new(repo), branch))
    {
        return Err(CommandError::plain(kept));
    }
    gate(&remove_worktree_argv(&made.path, false))
        .map_err(|why| CommandError::plain(format!("removing it was refused: {why}")))?;
    let refuse_foreign = || -> Result<(), CommandError> {
        let foreign = made.foreign_ignored().map_err(|error| {
            error.wrap(|why| format!("its ignored files could not be listed: {why}"))
        })?;
        if foreign.is_empty() {
            return Ok(());
        }
        Err(CommandError::plain(format!(
            "it holds ignored files Waylode did not put there: {}",
            named(&foreign)
        )))
    };
    refuse_foreign()?;
    // And again last: a `pre_remove` hook can run for minutes in between.
    let removal = remove_made_worktree(repo, &made.path, caller, &mut |_| refuse_foreign())?;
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
    let listing = whole_listing(
        path,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--ignored",
            "--untracked-files=all",
            "--no-renames",
            "--ignore-submodules=none",
        ],
        MAX_OUTPUT_BYTES,
    )?;
    let held: Vec<String> = listing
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::git_in;

    #[test]
    fn work_in_a_submodule_that_a_setting_hides_was_put_there() {
        let dir = tempfile::tempdir().unwrap();
        let (tree, lib) = (dir.path(), dir.path().join("lib"));
        git_in(tree, &["init", "-q"]);
        std::fs::create_dir(&lib).unwrap();
        git_in(&lib, &["init", "-q"]);
        for made in [tree, lib.as_path()] {
            git_in(made, &["config", "user.name", "Test User"]);
            git_in(made, &["config", "user.email", "user@example.com"]);
        }
        git_in(&lib, &["commit", "-q", "--allow-empty", "-m", "lib"]);
        let modules = "[submodule \"lib\"]\n\tpath = lib\n\turl = ../lib\n\tignore = all\n";
        std::fs::write(tree.join(".gitmodules"), modules).unwrap();
        git_in(tree, &["add", ".gitmodules", "lib"]);
        git_in(tree, &["commit", "-q", "-m", "a submodule"]);
        crate::test_support::trust_repo(tree);
        refuse_if_worked_in(tree).expect("nobody worked in it");

        git_in(&lib, &["commit", "-q", "--allow-empty", "-m", "work"]);
        let held = refuse_if_worked_in(tree).expect_err("the work was not seen");
        assert!(held.contains("lib"), "{}", held.message());
    }

    /// Everything ignored here is Waylode's as far as the record says, so only
    /// the cut itself can stop the removal.
    #[test]
    fn a_listing_cut_short_is_not_taken_for_the_whole_of_it() {
        let dir = tempfile::tempdir().unwrap();
        git_in(dir.path(), &["init", "-q"]);
        std::fs::write(dir.path().join(".gitignore"), "cache/\n").unwrap();
        std::fs::create_dir(dir.path().join("cache")).unwrap();
        for file in 0..200 {
            std::fs::write(dir.path().join(format!("cache/file-{file:03}")), "x").unwrap();
        }
        let mut made = MadeWorktree::new(dir.path().to_str().unwrap(), false);
        made.place("cache", now_ns());
        assert_eq!(made.foreign_ignored().unwrap(), Vec::<String>::new());
        let cut = made.foreign_ignored_within(64);
        assert!(cut.is_err(), "{cut:?}");
    }

    #[test]
    fn a_new_branch_that_may_not_be_deleted_keeps_the_worktree() {
        let repo = crate::test_support::git_repo();
        // Without a commit there is no branch yet, and so nothing to keep.
        git_in(
            repo.path(),
            &["commit", "-q", "--allow-empty", "-m", "base"],
        );
        let root = repo.path().to_str().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        git_in(repo.path(), &["config", "gitpulse.lockedBranch", "kept"]);
        let mut asked = 0;
        // (the branch, whether this call made it, whether the worktree stays)
        for (branch, ours, stays) in [
            ("kept/new", true, true),
            ("kept/old", false, false),
            ("feat/new", true, false),
        ] {
            let lane = elsewhere.path().join(branch.replace('/', "-"));
            let lane = lane.to_str().unwrap();
            git_in(repo.path(), &["worktree", "add", "-q", "-b", branch, lane]);
            let made = MadeWorktree::new(lane, false);
            let undone = undo_new_worktree(
                root,
                &made,
                ours.then_some(branch),
                HookCaller::Person,
                &mut |_| {
                    asked += 1;
                    Ok(())
                },
            );
            assert_eq!(undone.is_err(), stays, "{branch}: {undone:?}");
            assert_eq!(Path::new(lane).is_dir(), stays, "{branch}");
        }
        assert_eq!(asked, 2, "a worktree that stays is not judged for removal");
    }

    /// The level that holds an agent's `pre_remove` hook back held back the
    /// `post_create` of the same request too, so there is nothing to take down,
    /// and a worktree nobody was given goes.
    #[test]
    fn an_undone_creation_goes_where_its_pre_remove_hook_may_not_run() {
        let repo = crate::test_support::git_repo();
        git_in(
            repo.path(),
            &["commit", "-q", "--allow-empty", "-m", "base"],
        );
        let hooks = r#"{"worktree":{"pre_remove":["exit 1"]}}"#;
        std::fs::create_dir_all(repo.path().join(".gitpulse")).unwrap();
        std::fs::write(repo.path().join(".gitpulse/hooks.json"), hooks).unwrap();
        crate::engine::approve_worktree_hooks(repo.path(), hooks).expect("approved");
        let elsewhere = tempfile::tempdir().unwrap();
        let lane = elsewhere.path().join("undone");
        let lane = lane.to_str().unwrap();
        git_in(
            repo.path(),
            &["worktree", "add", "-q", "-b", "feat/undone", lane],
        );
        let _policy = crate::isolation::effective::SavedPolicyForTest::posture("contained");
        let removal = undo_new_worktree(
            repo.path().to_str().unwrap(),
            &MadeWorktree::new(lane, false),
            Some("feat/undone"),
            HookCaller::Agent,
            &mut |_| Ok(()),
        )
        .expect("undone");
        assert!(!Path::new(lane).exists());
        let said = removal.hook_notice.expect("the skip is reported");
        assert!(
            said.contains("pre_remove") && said.contains("contained"),
            "{said}"
        );
    }

    #[test]
    fn a_recorded_directory_does_not_cover_its_neighbours() {
        let mut made = MadeWorktree::new("/unused", false);
        made.place("target", 10);
        assert!(made.put_there("target/debug/a.o", 10));
        assert!(!made.put_there("target/debug/a.o", 11), "changed since");
        assert!(!made.put_there("target-notes/a.md", 5));
        assert!(!made.put_there("sub/target/a.o", 5));
    }
}
