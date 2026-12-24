// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::engine::worktree::add_worktree;
use crate::harness::host_route::AgentSafe;
use std::cell::{Cell, RefCell};

fn git(dir: &Path, args: &[&str]) {
    use crate::procguard::LockedSpawn;
    let out = crate::test_support::pinned_git_command()
        .arg("-C")
        .arg(dir)
        .args(args)
        .output_locked()
        .expect("git");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// A repository on `main` with one commit, and a path for a worktree.
fn repo() -> (tempfile::TempDir, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let root = crate::engine::process::canonicalize_plain(dir.path()).unwrap();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "T"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "start"]);
    crate::test_support::trust_repo(&repo);
    let lane = root.join("lane").to_string_lossy().into_owned();
    (dir, repo.to_string_lossy().into_owned(), lane)
}

fn made(repo: &str, lane: &str) {
    add_worktree(repo, lane, Some("feature"), Some("HEAD"), false).expect("worktree add");
}

#[test]
fn only_a_directory_this_call_made_may_be_forced_away() {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();

    // Somebody else's, whatever is in it.
    std::fs::create_dir(path("theirs")).unwrap();
    assert!(Absent::at(&path("theirs")).is_none());
    std::fs::write(path("file"), "x").unwrap();
    assert!(Absent::at(&path("file")).is_none());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(path("nowhere"), path("link")).unwrap();
        assert!(
            Absent::at(&path("link")).is_none(),
            "a dangling link is something"
        );
    }

    // Nothing was made.
    assert!(Absent::at(&path("never")).unwrap().created().is_none());

    // This call's own, and only that path.
    let absent = Absent::at(&path("mine")).unwrap();
    std::fs::create_dir(path("mine")).unwrap();
    let removal = absent.created().expect("made here").removal();
    assert_eq!(
        removal.line().full(),
        ["git", "worktree", "remove", "--force", &path("mine")]
    );
    assert!(AgentSafe::of(&removal).is_some());
    let theirs = crate::engine::worktree::remove_worktree_argv(&path("theirs"), true);
    assert!(AgentSafe::of(&theirs).is_none());
}

/// A landing removes the folder it checked the merge in by force. The code it
/// checked may have put something else there since.
#[test]
fn a_landing_forces_away_only_the_very_folder_it_made() {
    use crate::harness::host_route::{HostRoute, McpTool};
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
    let landing = HostRoute::tool(McpTool::WorktreeMerge, false);
    let absent = Absent::at(&path("scratch")).unwrap();
    std::fs::create_dir(path("scratch")).unwrap();
    let made = absent.created().unwrap();
    assert!(landing.marks(&made.removal().line()));
    let theirs = crate::engine::worktree::remove_worktree_argv(&path("lane"), true);
    assert!(!landing.marks(&theirs.line()));

    let ran = Cell::new(0);
    let remove = || {
        made.remove(
            &mut |_| Ok(()),
            || Ok(()),
            |_| {
                ran.set(ran.get() + 1);
                Ok(String::new())
            },
        )
    };
    remove().unwrap();
    assert_eq!(ran.get(), 1);

    // Gone, then a link to somebody's folder, then another folder of that name.
    std::fs::rename(path("scratch"), path("moved")).unwrap();
    assert!(remove().is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(path("moved"), path("scratch")).unwrap();
        assert!(remove().is_err(), "a link to the very folder is a link");
        std::fs::remove_file(path("scratch")).unwrap();
    }
    std::fs::create_dir(path("scratch")).unwrap();
    assert!(remove().is_err(), "another folder of that name");
    assert_eq!(ran.get(), 1);
}

#[test]
fn a_backed_removal_asks_the_gate_then_looks_again_then_removes() {
    let order = RefCell::new(Vec::new());
    remove_unchanged(
        "/w/a",
        &mut |argv| {
            order.borrow_mut().push(argv.full().join(" "));
            Ok(())
        },
        &|| {
            order.borrow_mut().push("look".into());
            Ok(())
        },
        || {
            order.borrow_mut().push("remove".into());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        order.into_inner(),
        ["git worktree remove --force /w/a", "look", "remove"]
    );
}

#[test]
fn a_tree_that_changed_while_the_gate_was_asked_is_kept() {
    let changed = Cell::new(false);
    let removed = Cell::new(false);
    let answer = remove_unchanged(
        "/w/a",
        &mut |_| {
            changed.set(true); // someone saves a file while the gate thinks
            Ok(())
        },
        &|| {
            if changed.get() {
                Err(CommandError::plain("it changed"))
            } else {
                Ok(())
            }
        },
        || {
            removed.set(true);
            Ok(())
        },
    );
    assert_eq!(answer.unwrap_err().message(), "it changed");
    assert!(!removed.get());

    let answer = remove_unchanged(
        "/w/a",
        &mut |_| Err(CommandError::plain("refused")),
        &|| panic!("nothing is looked at after a refusal"),
        || {
            removed.set(true);
            Ok(())
        },
    );
    assert_eq!(answer.unwrap_err().message(), "refused");
    assert!(!removed.get());
}

#[test]
fn a_timer_takes_back_only_waylodes_own_clean_and_integrated_worktree() {
    let (_dir, repo, lane) = repo();
    made(&repo, &lane);
    assert!(matches!(IdleWorktree::check(&repo, &lane), Idle::Yes(_)));

    // Unsaved work.
    std::fs::write(Path::new(&lane).join("notes"), "x").unwrap();
    assert!(
        matches!(IdleWorktree::check(&repo, &lane), Idle::Busy(why) if why.contains("uncommitted"))
    );

    // Saved, but on no other branch.
    git(Path::new(&lane), &["add", "notes"]);
    git(Path::new(&lane), &["commit", "-q", "-m", "work"]);
    assert!(
        matches!(IdleWorktree::check(&repo, &lane), Idle::Busy(why) if why.contains("not integrated"))
    );

    git(Path::new(&repo), &["merge", "-q", "--ff-only", "feature"]);
    assert!(matches!(IdleWorktree::check(&repo, &lane), Idle::Yes(_)));
}

#[test]
fn a_name_or_a_place_does_not_say_waylode_made_a_worktree() {
    let (dir, repo, _) = repo();
    let theirs = Path::new(&repo).join(".gitpulse/worktrees/agent-1");
    let theirs = theirs.to_str().unwrap();
    git(
        Path::new(&repo),
        &["worktree", "add", "-q", "-b", "waylode/agent-1", theirs],
    );
    assert!(matches!(IdleWorktree::check(&repo, theirs), Idle::NotOurs));

    // Waylode's, then moved to another branch by whoever works in it.
    let lane = dir.path().canonicalize().unwrap().join("lane");
    let lane = lane.to_str().unwrap();
    made(&repo, lane);
    // It is known by its record, in whichever spelling of its path it is asked for.
    for spelled in [lane, &crate::engine::process::plain_path_text(lane)] {
        let found = IdleWorktree::check(&repo, spelled);
        assert!(!matches!(found, Idle::NotOurs), "{spelled}");
    }
    git(Path::new(lane), &["switch", "-q", "-c", "elsewhere"]);
    assert!(matches!(IdleWorktree::check(&repo, lane), Idle::NotOurs));
}
