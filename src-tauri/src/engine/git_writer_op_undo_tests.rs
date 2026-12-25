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
    assert_eq!(refused_at, 5, "one refusal per command");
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
    assert_eq!(backups.lines().count(), 3, "{backups}");
    let main_moved_to = rev(&root, "busy~1");
    for (name, oid) in [
        ("later-", &fixture.later),
        ("tags-made-since-", &fixture.later),
        ("main-", &main_moved_to),
    ] {
        assert!(
            backups
                .lines()
                .any(|line| line.contains(&format!("backups/{name}")) && line.ends_with(oid)),
            "{backups}"
        );
    }
}

/// Runs `script` once, the `at`-th time git runs the `post-checkout` hook.
#[cfg(unix)]
fn on_checkout(root: &Path, at: usize, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    let count = root.join(".git/checkouts");
    let hook = root.join(".git/hooks/post-checkout");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\necho x >> '{count}'\n[ \"$(wc -l < '{count}' | tr -d ' ')\" = {at} ] || exit 0\n\
             unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE\n{script}\n",
            count = count.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The refs have moved when the branch turns out not to be free any more: the
/// undo takes back what it did.
#[cfg(unix)]
#[test]
fn an_undo_that_fails_after_the_refs_moved_puts_everything_back() {
    let fixture = after_an_operation();
    let root = fixture.root.clone();
    let lane = root.parent().unwrap().join("lane");
    let before = state(&root);
    // Every check is behind it when another worktree takes the branch.
    on_checkout(
        &root,
        1,
        &format!("git worktree add -q '{}' main", lane.display()),
    );
    let error = undo(&fixture, &mut |_| Ok(())).unwrap_err();
    assert!(lane.exists(), "{}", error.message());
    assert!(
        error.message().contains("Everything is as it was."),
        "{}",
        error.message()
    );
    assert_eq!(state(&root), before);
}

/// The first command stops halfway: `HEAD` is where it was, files are not. That
/// is not called "as it was".
#[test]
fn an_undo_whose_first_step_stops_halfway_says_so() {
    for confirm_dirty in [false, true] {
        let mut fixture = after_an_operation();
        let root = fixture.root.clone();
        fixture.plan.confirm_dirty = confirm_dirty;
        for (name, value) in [("clean", "cat"), ("smudge", "false"), ("required", "true")] {
            git_in(&root, &["config", &format!("filter.stops.{name}"), value]);
        }
        std::fs::write(root.join(".git/info/attributes"), "a.txt filter=stops\n").unwrap();
        let before = state(&root);
        let error = undo(&fixture, &mut |_| Ok(())).unwrap_err();
        let after = state(&root);
        assert_eq!(
            (&after.0, &after.1, &after.2),
            (&before.0, &before.1, &before.2)
        );
        assert_ne!(after.3, before.3, "the fixture stops it halfway");
        assert!(
            error.message().contains("Not everything is as it was")
                && error.message().contains("git status"),
            "{}",
            error.message()
        );
    }
}

/// Somebody saves a file in the middle of it. The stash does not go over it,
/// and neither does taking the undo back.
#[cfg(unix)]
#[test]
fn an_undo_never_discards_a_file_written_while_it_runs() {
    let mut fixture = after_an_operation();
    let root = fixture.root.clone();
    let refs = |root: &Path| state(root).0;
    let before = refs(&root);
    for confirm_dirty in [false, true] {
        fixture.plan.confirm_dirty = confirm_dirty;
        let _ = std::fs::remove_file(root.join(".git/checkouts"));
        on_checkout(
            &root,
            2,
            &format!("printf 'just saved' > '{}/a.txt'", root.display()),
        );
        let error = undo(&fixture, &mut |_| Ok(())).unwrap_err();
        assert!(
            error.message().contains("git status"),
            "{}",
            error.message()
        );
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "just saved"
        );
        assert_eq!(refs(&root), before, "the branches are back");
        std::fs::remove_file(root.join(".git/hooks/post-checkout")).unwrap();
        git_in(&root, &["reset", "-q", "--hard"]);
        git_in(&root, &["switch", "-q", "later"]);
    }
}

/// The snapshot's commit has a file that git ignores by now, so nobody was told
/// that it is there. It is not written over, whenever it came.
#[test]
fn an_undo_does_not_write_over_a_file_git_ignores() {
    for confirm_dirty in [false, true] {
        for before_asking in [false, true] {
            let mut fixture = after_an_operation();
            let root = fixture.root.clone();
            git_in(&root, &["rm", "-q", "a.txt"]);
            git_in(&root, &["commit", "-q", "-m", "no longer tracked"]);
            std::fs::write(root.join(".git/info/exclude"), ".devcouncil/\na.txt\n").unwrap();
            fixture.plan =
                GitWriter::prepare_op_undo(root.to_str().unwrap(), fixture.plan.seq).unwrap();
            fixture.plan.confirm_dirty = confirm_dirty;
            let write = || std::fs::write(root.join("a.txt"), "a secret\n").unwrap();
            if before_asking {
                write();
            }
            let refs = state(&root).0;
            let mut asked = 0;
            let error = undo(&fixture, &mut |_| {
                asked += 1;
                write();
                Ok(())
            })
            .unwrap_err();
            assert_eq!(asked == 0, before_asking);
            assert!(
                error.message().contains("write over a.txt")
                    && error.message().contains("Nothing was changed"),
                "{}",
                error.message()
            );
            assert_eq!(
                std::fs::read_to_string(root.join("a.txt")).unwrap(),
                "a secret\n"
            );
            assert_eq!(state(&root).0, refs);
            assert_eq!(
                read_head_symbolic_ref(&root).unwrap().as_deref(),
                Some("refs/heads/later")
            );
        }
    }
}

/// A file where the snapshot has a folder is in the way too.
#[test]
fn what_is_in_the_way_of_a_path_is_found_above_it_too() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("folder")).unwrap();
    std::fs::write(dir.path().join("folder/file"), "").unwrap();
    for (path, found) in [
        ("folder/file", Some("folder/file")),
        ("folder/file/deeper/x", Some("folder/file")),
        ("folder", Some("folder")),
        ("folder/none", None),
        ("none/x", None),
    ] {
        assert_eq!(at_or_above(dir.path(), path).as_deref(), found, "{path}");
    }
}

/// The working tree was clean, or as reviewed, before the gate was asked.
#[test]
fn an_undo_looks_at_the_files_again_after_it_asked() {
    let mut fixture = after_an_operation();
    let root = fixture.root.clone();
    for (confirm_dirty, name) in [(false, "a.txt"), (true, "b.txt")] {
        fixture.plan.confirm_dirty = confirm_dirty;
        let before = state(&root).0;
        let mut asked = 0;
        let error = undo(&fixture, &mut |_| {
            asked += 1;
            if asked == 1 {
                std::fs::write(root.join(name), "just saved\n").unwrap();
            }
            Ok(())
        })
        .unwrap_err();
        assert!(
            error
                .message()
                .contains("while this undo was being checked"),
            "{}",
            error.message()
        );
        assert_eq!(
            std::fs::read_to_string(root.join(name)).unwrap(),
            "just saved\n"
        );
        assert_eq!(state(&root).0, before);
    }
}

/// A branch moves back only when that is nobody else's: not under a worktree
/// that has it, or is rebasing it, and not when it is protected.
#[test]
fn an_undo_leaves_a_moved_branch_that_is_held_where_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let (root, lane) = (base.join("repo"), base.join("lane"));
    std::fs::create_dir(&root).unwrap();
    git_in(&root, &["init", "-q", "-b", "main"]);
    git_in(&root, &["config", "user.name", "Ada"]);
    git_in(&root, &["config", "user.email", "ada@example.invalid"]);
    crate::test_support::trust_repo(&root);
    std::fs::write(root.join(".git/info/exclude"), ".devcouncil/\n.waylode/\n").unwrap();
    commit(&root, "a.txt", "one\n");
    for branch in ["busy", "release/9", "free"] {
        git_in(&root, &["branch", branch]);
    }
    let path = root.to_str().unwrap();
    let snapshot =
        GitWriter::record_op_snapshot(path, "git merge", None, None, &OpAsk::default()).unwrap();
    git_in(
        &root,
        &["worktree", "add", "-q", lane.to_str().unwrap(), "busy"],
    );
    let new = commit(&lane, "b.txt", "b\n");
    git_in(&root, &["branch", "-f", "release/9", &new]);
    git_in(&root, &["branch", "-f", "free", &new]);
    std::fs::create_dir_all(root.join(".waylode")).unwrap();
    std::fs::write(
        root.join(".waylode/ci.toml"),
        "[land_queue]\nprotected_branches = [\"release/*\"]\n",
    )
    .unwrap();

    let plan = GitWriter::prepare_op_undo(path, snapshot.seq).unwrap();
    let outcome = GitWriter::undo_op_snapshot_with_gate(path, &plan, &mut |_| Ok(())).unwrap();
    for held in ["busy", "release/9"] {
        assert_eq!(rev(&root, &format!("refs/heads/{held}")), new);
        assert!(
            outcome
                .kept
                .iter()
                .any(|kept| kept.starts_with(&format!("{held} was not moved back"))),
            "{:?}",
            outcome.kept
        );
    }
    assert_eq!(git_text(&lane, &["status", "--porcelain"]).unwrap(), "");
    assert_eq!(rev(&root, "refs/heads/free"), rev(&root, "refs/heads/main"));
    let backups = git_text(
        &root,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/gitpulse/backups/",
        ],
    )
    .unwrap();
    assert_eq!(backups.lines().count(), 1, "{backups}");
    assert!(backups.contains("backups/free-"), "{backups}");

    // In the middle of a rebase the worktree is on no branch, and has it still.
    git_in(&root, &["branch", "-f", "free", &new]);
    git_in(&lane, &["switch", "-q", "--detach"]);
    let git_dir = crate::engine::git_cli::resolve_git_dir(&lane).unwrap();
    std::fs::create_dir(git_dir.join("rebase-merge")).unwrap();
    std::fs::write(git_dir.join("rebase-merge/head-name"), "refs/heads/busy\n").unwrap();
    let plan = GitWriter::prepare_op_undo(path, snapshot.seq).unwrap();
    GitWriter::undo_op_snapshot_with_gate(path, &plan, &mut |_| Ok(())).unwrap();
    assert_eq!(rev(&root, "refs/heads/busy"), new);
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

    // The branch it had checked out may not be moved back.
    let mut fixture = after_an_operation();
    std::fs::create_dir_all(fixture.root.join(".waylode")).unwrap();
    std::fs::write(
        fixture.root.join(".waylode/ci.toml"),
        "[land_queue]\nprotected_branches = [\"main\"]\n",
    )
    .unwrap();
    std::fs::write(
        fixture.root.join(".git/info/exclude"),
        ".devcouncil/\n.waylode/\n",
    )
    .unwrap();
    fixture.plan =
        GitWriter::prepare_op_undo(fixture.root.to_str().unwrap(), fixture.plan.seq).unwrap();
    let before = state(&fixture.root);
    let error = undo(&fixture, nobody).unwrap_err();
    assert!(
        error.message().contains("may not be moved back"),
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

/// A restore leaves `HEAD` where it was, and from a clean tree it keeps no
/// stash, so the files are the only thing its undo has to put back.
#[test]
fn an_undo_of_a_turn_checkpoint_restore_puts_the_files_back() {
    use crate::engine::turn_checkpoint::{
        capture_turn_checkpoint, restore_turn_checkpoint, CaptureConfig, CaptureRequest, TurnEvent,
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    git_in(&root, &["init", "-q", "-b", "main"]);
    git_in(&root, &["config", "user.name", "Ada"]);
    git_in(&root, &["config", "user.email", "ada@example.invalid"]);
    git_in(&root, &["config", "commit.gpgsign", "false"]);
    crate::test_support::trust_repo(&root);
    std::fs::write(root.join(".git/info/exclude"), ".devcouncil/\n").unwrap();
    let head = commit(&root, "a.txt", "committed\n");
    let path = root.to_str().unwrap();
    let read = || std::fs::read_to_string(root.join("a.txt")).unwrap();

    std::fs::write(root.join("a.txt"), "checkpoint\n").unwrap();
    let checkpoint = capture_turn_checkpoint(
        path,
        &CaptureRequest {
            event: TurnEvent::TurnEnd,
            session_id: Some("undo"),
            label: Some("turn"),
        },
        &CaptureConfig::production(),
    )
    .ref_name
    .expect("a checkpoint");
    git_in(&root, &["checkout", "-q", "--", "a.txt"]);

    // From a clean tree: no stash was kept.
    let restored = restore_turn_checkpoint(&root, &root, &checkpoint, false).unwrap();
    assert_eq!(read(), "checkpoint\n");
    let mut plan = GitWriter::prepare_op_undo(path, restored.op_snapshot_seq).unwrap();
    plan.confirm_dirty = true;
    GitWriter::undo_op_snapshot_with_gate(path, &plan, &mut |_| Ok(())).unwrap();
    assert_eq!(read(), "committed\n");
    assert_eq!(rev(&root, "HEAD"), head);
    assert_eq!(
        read_head_symbolic_ref(&root).unwrap().as_deref(),
        Some("refs/heads/main")
    );
    assert_eq!(git_text(&root, &["status", "--porcelain=v1"]).unwrap(), "");

    // From a dirty one: the stash has what was there.
    std::fs::write(root.join("a.txt"), "unsaved\n").unwrap();
    let restored = restore_turn_checkpoint(&root, &root, &checkpoint, true).unwrap();
    assert_eq!(read(), "checkpoint\n");
    let mut plan = GitWriter::prepare_op_undo(path, restored.op_snapshot_seq).unwrap();
    plan.confirm_dirty = true;
    GitWriter::undo_op_snapshot_with_gate(path, &plan, &mut |_| Ok(())).unwrap();
    assert_eq!(read(), "unsaved\n");
    assert_eq!(rev(&root, "HEAD"), head);
}
