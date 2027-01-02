// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Fails any test in which a command Waylode built was judged for one folder
//! and git was started in another.
//!
//! It sits at the two points everything passes: [`super::host_route::HostRoute`]
//! reports what was allowed and where, and `engine::git_cli` what starts. So a
//! new command needs no entry in a list to be covered: any test that runs it
//! through a real route compares the two.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Allowed commands kept per thread. A route judges at most a few before the
/// first of them runs.
const KEPT: usize = 32;

thread_local! {
    static JUDGED: RefCell<VecDeque<(Vec<String>, PathBuf)>> = const { RefCell::new(VecDeque::new()) };
}

/// Commands that change a branch, `HEAD`, an index, a working tree, a stash or
/// a worktree. Reading ones and those that only write objects are left out.
const CHANGING: &[&str] = &[
    "branch",
    "checkout",
    "checkout-index",
    "clean",
    "commit",
    "merge",
    "mv",
    "read-tree",
    "rebase",
    "reset",
    "restore",
    "rm",
    "sparse-checkout",
    "stash apply",
    "stash branch",
    "stash drop",
    "stash pop",
    "stash push",
    "stash store",
    "switch",
    "symbolic-ref HEAD",
    "tag",
    "update-index",
    "update-ref",
    "worktree add",
    "worktree lock",
    "worktree move",
    "worktree prune",
    "worktree remove",
    "worktree repair",
    "worktree unlock",
];

/// What [`during`] saw: the lines a route allowed, and the changing ones that
/// started, in order and without the program.
#[derive(Debug, Default)]
pub(crate) struct Seen {
    pub(crate) allowed: Vec<String>,
    pub(crate) started: Vec<String>,
}

impl Seen {
    /// Every changing command that started had been allowed, word for word.
    #[track_caller]
    pub(crate) fn assert_only_what_was_allowed_ran(&self) {
        assert!(!self.started.is_empty(), "nothing was seen to start");
        for line in &self.started {
            assert!(
                self.allowed.contains(line),
                "`git {line}` ran and was not judged so: {self:#?}"
            );
        }
    }
}

thread_local! {
    static SEEN: RefCell<Option<Seen>> = const { RefCell::new(None) };
}

/// Runs `run` and says what was allowed and what started on this thread.
pub(crate) fn during<T>(run: impl FnOnce() -> T) -> (T, Seen) {
    SEEN.set(Some(Seen::default()));
    let value = run();
    (value, SEEN.take().unwrap_or_default())
}

/// A route allowed `words` (without the program).
pub(crate) fn allowed(words: &[&str]) {
    SEEN.with_borrow_mut(|seen| {
        if let Some(seen) = seen {
            seen.allowed.push(words.join(" "));
        }
    });
}

fn top_of(dir: &Path) -> PathBuf {
    let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    dir.ancestors()
        .find(|dir| dir.join(".git").exists())
        .unwrap_or(&dir)
        .to_path_buf()
}

/// `words` (without the program) may run in `root`.
pub(crate) fn judged(words: &[&str], root: &str) {
    JUDGED.with_borrow_mut(|judged| {
        if judged.len() == KEPT {
            judged.pop_front();
        }
        let words = words.iter().map(|word| (*word).to_string()).collect();
        judged.push_back((words, top_of(Path::new(root))));
    });
}

/// `words`, allowed in `root`, will not run after all.
pub(crate) fn withdrawn(words: &[&str], root: &Path) {
    let root = top_of(root);
    JUDGED.with_borrow_mut(|judged| {
        let at = judged
            .iter()
            .rposition(|(kept, at)| *at == root && kept == words);
        if let Some(at) = at {
            judged.remove(at);
        }
    });
}

/// Git starts with `args` in `dir`.
pub(crate) fn started(args: &[&str], dir: &Path) {
    let is_internal_op_snapshot_ref = args.first() == Some(&"update-ref")
        && (args
            .get(1)
            .is_some_and(|r| r.starts_with("refs/gitpulse/ops/"))
            || (args.get(1) == Some(&"-d")
                && args
                    .get(2)
                    .is_some_and(|r| r.starts_with("refs/gitpulse/ops/"))));
    let line = args.join(" ");
    if !is_internal_op_snapshot_ref
        && CHANGING
            .iter()
            .any(|verb| line == *verb || line.starts_with(&format!("{verb} ")))
    {
        SEEN.with_borrow_mut(|seen| {
            if let Some(seen) = seen {
                seen.started.push(line);
            }
        });
    }
    let allowed = JUDGED.with_borrow_mut(|judged| {
        let at = judged.iter().rposition(|(words, _)| words == args)?;
        judged.remove(at)
    });
    if let Some((words, root)) = allowed {
        let dir = top_of(dir);
        assert_eq!(
            root,
            dir,
            "`git {}` was judged for the first folder and started in the second; \
             use GateArgv::judged_in",
            words.join(" ")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_started_where_it_was_judged_passes_and_elsewhere_fails() {
        let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let args = ["stash", "create"];
        judged(&args, here.path().to_str().unwrap());
        started(&args, here.path());
        // Spent: the same words started again were not judged again.
        started(&args, there.path());

        // Asked for in case, and not needed.
        judged(&args, here.path().to_str().unwrap());
        withdrawn(&args, here.path());
        started(&args, there.path());

        judged(&args, here.path().to_str().unwrap());
        started(&["status"], there.path());
        let elsewhere = std::panic::catch_unwind(|| started(&args, there.path()));
        assert!(elsewhere.is_err());
    }
}
