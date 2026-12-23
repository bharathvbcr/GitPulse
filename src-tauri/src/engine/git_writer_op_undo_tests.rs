// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::harness::host_route::app_route_for_tests;
use crate::test_support::git_in;

fn rev(dir: &Path, name: &str) -> String {
    git_text(dir, &["rev-parse", "--verify", name])
        .unwrap()
        .trim()
        .to_string()
}

fn commit(dir: &Path, name: &str, text: &str) -> String {
    std::fs::write(dir.join(name), text).unwrap();
    git_in(dir, &["add", "--", name]);
    git_in(dir, &["commit", "-q", "-m", name]);
    rev(dir, "HEAD")
}

/// A snapshot of `main` with uncommitted work, then an operation that moved
/// `main`, made `later` and a tag, and left `later` checked out.
struct Undo {
    _dir: tempfile::TempDir,
    root: PathBuf,
    plan: OpUndoPlan,
    main_before: String,
    later: String,
}

fn after_an_operation() -> Undo {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    git_in(&root, &["init", "-q", "-b", "main"]);
    git_in(&root, &["config", "user.name", "Ada"]);
    git_in(&root, &["config", "user.email", "ada@example.invalid"]);
    git_in(&root, &["config", "commit.gpgsign", "false"]);
    crate::test_support::trust_repo(&root);
    std::fs::write(root.join(".git/info/exclude"), ".devcouncil/\n").unwrap();
    let main_before = commit(&root, "a.txt", "one\n");
    std::fs::write(root.join("a.txt"), "one, unsaved\n").unwrap();
    let snapshot = GitWriter::record_op_snapshot(
        root.to_str().unwrap(),
        "git rebase",
        None,
        None,
        &OpAsk::default(),
    )
    .unwrap();
    assert!(snapshot.stash_oid.is_some());
    git_in(&root, &["reset", "-q", "--hard", "HEAD"]);
    commit(&root, "a.txt", "two\n");
    git_in(&root, &["switch", "-q", "-c", "later"]);
    let later = commit(&root, "b.txt", "b\n");
    git_in(&root, &["tag", "made-since"]);
    let plan = GitWriter::prepare_op_undo(root.to_str().unwrap(), snapshot.seq).unwrap();
    Undo {
        _dir: dir,
        root,
        plan,
        main_before,
        later,
    }
}

/// Everything an undo may change.
fn state(
    root: &Path,
) -> (
    String,
    Option<String>,
    Option<String>,
    String,
    Vec<Option<String>>,
) {
    let read = |name: &str| std::fs::read_to_string(root.join(name)).ok();
    (
        git_text(root, &["for-each-ref", "--format=%(refname) %(objectname)"]).unwrap(),
        read_head_symbolic_ref(root).unwrap(),
        read_head_oid(root).unwrap(),
        git_text(root, &["status", "--porcelain=v1"]).unwrap(),
        vec![read("a.txt"), read("b.txt")],
    )
}

fn undo(
    fixture: &Undo,
    gate: crate::engine::worktree::GitWriteGate<'_>,
) -> Result<OpUndoOutcome, CommandError> {
    GitWriter::undo_op_snapshot_with_gate(fixture.root.to_str().unwrap(), &fixture.plan, gate)
}

/// Whichever command the gate refuses, nothing has happened yet.
#[test]
fn an_undo_refused_at_any_of_its_commands_changes_nothing() {
    let fixture = after_an_operation();
    let before = state(&fixture.root);
    let mut refused_at = 0;
    loop {
        let mut asked = 0;
        let answer = undo(&fixture, &mut |_| {
            asked += 1;
            if asked == refused_at + 1 {
                Err("refused by the fixture".into())
            } else {
                Ok(())
            }
        });
        if answer.is_ok() {
            break;
        }
        assert_eq!(answer.unwrap_err().message(), "refused by the fixture");
        assert_eq!(state(&fixture.root), before, "refused at {refused_at}");
        refused_at += 1;
    }
    assert_eq!(refused_at, 6, "one refusal per command");
}

/// The commands are the ones Manvi accepts from Waylode, and what was judged is
/// what ran.
#[test]
fn an_undo_runs_only_the_lines_that_were_judged() {
    let fixture = after_an_operation();
    let route = app_route_for_tests();
    let (outcome, seen) = crate::harness::same_folder::during(|| {
        undo(&fixture, &mut |argv| {
            assert_eq!(route.marks(argv), cfg!(feature = "gui"), "{argv:?}");
            crate::harness::same_folder::allowed(&argv.full()[1..]);
            Ok(())
        })
    });
    let outcome = outcome.unwrap();
    seen.assert_only_what_was_allowed_ran();
    let stash = seen.allowed[3].clone();
    assert_eq!(
        seen.allowed,
        [
            format!("switch --detach {}", fixture.main_before),
            "update-ref --stdin".to_string(),
            "switch --no-guess main".to_string(),
            stash.clone(),
            "reset --hard HEAD".to_string(),
            "switch --no-guess later".to_string(),
        ]
    );
    assert!(stash.starts_with("stash apply --index "), "{stash}");

    assert_eq!(rev(&fixture.root, "refs/heads/main"), fixture.main_before);
    assert_eq!(
        outcome.head_after.as_deref(),
        Some(fixture.main_before.as_str())
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("a.txt")).unwrap(),
        "one, unsaved\n"
    );
    assert!(!fixture.root.join("b.txt").exists());
}

/// What is deleted can be had back; what may not be deleted stays and is named.
#[test]
fn an_undo_keeps_protected_branches_and_a_backup_of_each_it_deletes() {
    let mut fixture = after_an_operation();
    let root = fixture.root.clone();
    git_in(&root, &["branch", "release/9"]);
    git_in(&root, &["branch", "archive/old"]);
    let lane = root.parent().unwrap().join("lane");
    git_in(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "busy",
            lane.to_str().unwrap(),
        ],
    );
    std::fs::create_dir_all(root.join(".waylode")).unwrap();
    std::fs::write(
        root.join(".waylode/ci.toml"),
        "[land_queue]\nprotected_branches = [\"release/*\"]\n",
    )
    .unwrap();
    std::fs::write(root.join(".git/info/exclude"), ".devcouncil/\n.waylode/\n").unwrap();
    fixture.plan = GitWriter::prepare_op_undo(root.to_str().unwrap(), fixture.plan.seq).unwrap();

    let outcome = undo(&fixture, &mut |_| Ok(())).unwrap();

    for (branch, why) in [
        ("release/9", "protected_branches"),
        ("archive/old", "locked-in"),
        ("busy", "checked out"),
    ] {
        rev(&root, &format!("refs/heads/{branch}"));
        assert!(
            outcome
                .kept
                .iter()
                .any(|kept| kept.starts_with(&format!("{branch} was kept")) && kept.contains(why)),
            "{branch}: {:?}",
            outcome.kept
        );
    }
    assert_eq!(outcome.kept.len(), 3, "{:?}", outcome.kept);
    assert!(git_text(&root, &["rev-parse", "--verify", "refs/heads/later"]).is_err());
    assert!(git_text(&root, &["rev-parse", "--verify", "refs/tags/made-since"]).is_err());
    let backups = git_text(
        &root,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/gitpulse/backups/",
        ],
    )
    .unwrap();
    assert_eq!(backups.lines().count(), 2, "{backups}");
    for name in ["later-", "tags-made-since-"] {
        assert!(
            backups
                .lines()
                .any(|line| line.contains(&format!("backups/{name}"))
                    && line.ends_with(&fixture.later)),
            "{backups}"
        );
    }
}

/// The refs have moved when the branch turns out not to be free any more: the
/// undo takes back what it did.
#[test]
fn an_undo_that_fails_after_the_refs_moved_puts_everything_back() {
    let fixture = after_an_operation();
    let root = fixture.root.clone();
    let lane = root.parent().unwrap().join("lane");
    let before = state(&root);
    let mut asked = 0;
    let error = undo(&fixture, &mut |_| {
        asked += 1;
        if asked == 6 {
            // The checks are done; now another worktree takes the branch.
            git_in(
                &root,
                &["worktree", "add", "-q", lane.to_str().unwrap(), "main"],
            );
        }
        Ok(())
    })
    .unwrap_err();
    assert!(
        error.message().contains("Everything is as it was."),
        "{}",
        error.message()
    );
    assert_eq!(state(&root), before);
}

/// A ref that moved while the gate was asked is found before anything changes.
#[test]
fn an_undo_whose_refs_moved_meanwhile_changes_nothing() {
    let fixture = after_an_operation();
    let root = fixture.root.clone();
    let mut moved = None;
    let error = undo(&fixture, &mut |_| {
        if moved.is_none() {
            git_in(&root, &["branch", "-f", "main", "later"]);
            moved = Some(state(&root));
        }
        Ok(())
    })
    .unwrap_err();
    assert!(
        error.message().contains("refs/heads/main"),
        "{}",
        error.message()
    );
    assert_eq!(Some(state(&root)), moved);
}

/// What cannot be done is said before anybody is asked to allow it.
#[test]
fn an_undo_that_cannot_reach_the_snapshot_says_so_first() {
    let nobody = &mut |_: &GateArgv<'_>| -> Result<(), CommandError> {
        panic!("asked for an undo that cannot happen")
    };

    let fixture = after_an_operation();
    let lane = fixture.root.parent().unwrap().join("lane");
    git_in(
        &fixture.root,
        &["worktree", "add", "-q", lane.to_str().unwrap(), "main"],
    );
    let before = state(&fixture.root);
    let error = undo(&fixture, nobody).unwrap_err();
    assert!(
        error.message().contains("now the worktree at")
            && error.message().contains("Nothing was changed"),
        "{}",
        error.message()
    );
    assert_eq!(state(&fixture.root), before);

    // Before the first commit there is nothing to check out.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    git_in(&root, &["init", "-q", "-b", "main"]);
    git_in(&root, &["config", "user.name", "Ada"]);
    git_in(&root, &["config", "user.email", "ada@example.invalid"]);
    crate::test_support::trust_repo(&root);
    std::fs::write(root.join(".git/info/exclude"), ".devcouncil/\n").unwrap();
    let path = root.to_str().unwrap();
    let snapshot =
        GitWriter::record_op_snapshot(path, "git commit", None, None, &OpAsk::default()).unwrap();
    commit(&root, "a.txt", "one\n");
    let plan = GitWriter::prepare_op_undo(path, snapshot.seq).unwrap();
    let before = state(&root);
    let error = GitWriter::undo_op_snapshot_with_gate(path, &plan, nobody).unwrap_err();
    assert!(
        error.message().contains("first commit"),
        "{}",
        error.message()
    );
    assert_eq!(state(&root), before);
}

/// `git switch` answers with the hook's exit status although it switched.
#[cfg(unix)]
#[test]
fn a_failing_checkout_hook_does_not_stop_an_undo_halfway() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = after_an_operation();
    let hook = fixture.root.join(".git/hooks/post-checkout");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    undo(&fixture, &mut |_| Ok(())).unwrap();
    assert_eq!(rev(&fixture.root, "HEAD"), fixture.main_before);
    assert_eq!(
        read_head_symbolic_ref(&fixture.root).unwrap().as_deref(),
        Some("refs/heads/main")
    );
}
