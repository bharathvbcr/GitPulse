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

fn fresh_repo() -> (tempfile::TempDir, PathBuf) {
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
    commit(&root, "a.txt", "base\n");
    (dir, root)
}

fn undo_latest(root: &Path, confirm_dirty: bool) -> Result<OpUndoOutcome, CommandError> {
    let path = root.to_str().unwrap();
    let latest = GitWriter::latest_op_snapshot(path)?.expect("expected a recorded op snapshot");
    let plan = OpUndoPlan {
        seq: latest.seq,
        expected_refs: latest.expected_refs,
        confirm_dirty,
        reviewed_since: Some(latest.changed_since),
    };
    GitWriter::undo_op_snapshot_with_gate(path, &plan, &mut |_| Ok(()))
}

#[test]
fn unified_pre_op_snapshot_commit_undo_and_redo() {
    let (_dir, root) = fresh_repo();
    let path = root.to_str().unwrap();
    let head_before = rev(&root, "HEAD");

    // Stage a change and commit via commit_with_options.
    std::fs::write(root.join("a.txt"), "staged change\n").unwrap();
    git_in(&root, &["add", "--", "a.txt"]);
    let index_before = git_text(&root, &["diff", "--cached"]).unwrap();
    GitWriter::commit_with_options(
        path,
        "add staged change",
        false,
        crate::engine::git_writer::SecretPolicy::Enforce,
        true,
        None,
        None,
        crate::engine::git_writer::FixupMode::Standard,
        None,
        crate::engine::git_writer::CommitOptions::default(),
    )
    .unwrap();
    let commit_oid = rev(&root, "HEAD");
    assert_ne!(commit_oid, head_before);

    let latest = GitWriter::latest_op_snapshot(path).unwrap().unwrap();
    assert!(!latest.is_redo);
    assert_eq!(latest.command, "git commit");

    // Undo restores HEAD, index, and working tree.
    let undone = undo_latest(&root, false).unwrap();
    assert!(undone.pre_undo_seq.is_some());
    assert_eq!(rev(&root, "HEAD"), head_before);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "staged change\n"
    );
    assert_eq!(
        git_text(&root, &["diff", "--cached"]).unwrap(),
        index_before
    );

    // Latest snapshot is now the pre-undo snapshot (Redo).
    let redo_summary = GitWriter::latest_op_snapshot(path).unwrap().unwrap();
    assert!(redo_summary.is_redo);
    assert_eq!(Some(redo_summary.seq), undone.pre_undo_seq);

    // Redo restores the commit and clean tree (confirm_dirty: true since undo restored dirty index).
    let redone = undo_latest(&root, true).unwrap();
    assert!(redone.pre_undo_seq.is_some());
    assert_eq!(rev(&root, "HEAD"), commit_oid);
    assert_eq!(git_text(&root, &["status", "--porcelain=v1"]).unwrap(), "");
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "staged change\n"
    );
}

#[test]
fn unified_pre_op_snapshot_merge_undo_and_redo() {
    let (_dir, root) = fresh_repo();
    let path = root.to_str().unwrap();

    git_in(&root, &["switch", "-q", "-c", "feat"]);
    commit(&root, "feat.txt", "feature\n");
    git_in(&root, &["switch", "-q", "main"]);
    let main_before = commit(&root, "main.txt", "main work\n");

    GitWriter::merge_branch(
        path,
        "feat",
        crate::engine::git_writer::MergeMode::Default,
        &mut |_| Ok(()),
    )
    .unwrap();
    let merged_head = rev(&root, "HEAD");
    assert_ne!(merged_head, main_before);
    assert!(root.join("feat.txt").exists());

    let latest = GitWriter::latest_op_snapshot(path).unwrap().unwrap();
    assert!(!latest.is_redo);
    assert_eq!(latest.command, "git merge feat");

    // Undo restores main before the merge.
    let undone = undo_latest(&root, false).unwrap();
    assert!(undone.pre_undo_seq.is_some());
    assert_eq!(rev(&root, "HEAD"), main_before);
    assert!(!root.join("feat.txt").exists());

    // Redo restores the merge commit and feat.txt.
    let redone = undo_latest(&root, false).unwrap();
    assert!(redone.pre_undo_seq.is_some());
    assert_eq!(rev(&root, "HEAD"), merged_head);
    assert!(root.join("feat.txt").exists());
}

#[test]
fn unified_pre_op_snapshot_reset_undo_and_redo() {
    let (_dir, root) = fresh_repo();
    let path = root.to_str().unwrap();
    let first = rev(&root, "HEAD");
    let second = commit(&root, "a.txt", "second\n");
    std::fs::write(root.join("a.txt"), "unsaved edit\n").unwrap();

    GitWriter::reset(path, crate::engine::ResetMode::Hard, &first).unwrap();
    assert_eq!(rev(&root, "HEAD"), first);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "base\n"
    );

    // Undo restores second commit AND the unsaved working tree edit.
    let undone = undo_latest(&root, false).unwrap();
    assert!(undone.pre_undo_seq.is_some());
    assert_eq!(rev(&root, "HEAD"), second);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "unsaved edit\n"
    );

    // Redo restores the hard reset (confirm_dirty: true because undo restored dirty tree).
    let redone = undo_latest(&root, true).unwrap();
    assert!(redone.pre_undo_seq.is_some());
    assert_eq!(rev(&root, "HEAD"), first);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "base\n"
    );
    assert_eq!(git_text(&root, &["status", "--porcelain=v1"]).unwrap(), "");
}

#[test]
fn unified_pre_op_snapshot_rebase_update_refs_undo_and_redo() {
    let (_dir, root) = fresh_repo();
    let path = root.to_str().unwrap();

    git_in(&root, &["switch", "-q", "-c", "stack-base"]);
    let c1 = commit(&root, "c1.txt", "one\n");
    git_in(&root, &["switch", "-q", "-c", "stack-tip"]);
    let c2 = commit(&root, "c2.txt", "two\n");

    git_in(&root, &["switch", "-q", "main"]);
    let new_main = commit(&root, "main_advance.txt", "advance\n");
    git_in(&root, &["switch", "-q", "stack-tip"]);

    let base_before = rev(&root, "refs/heads/stack-base");
    let tip_before = rev(&root, "refs/heads/stack-tip");

    let steps = vec![
        crate::engine::RebaseStep {
            commit_id: c1,
            action: crate::engine::RebaseActionKind::Pick,
        },
        crate::engine::RebaseStep {
            commit_id: c2,
            action: crate::engine::RebaseActionKind::Pick,
        },
    ];
    let outcome =
        GitWriter::execute_rebase_sequence_with_update_refs(path, &new_main, &steps, true).unwrap();
    assert_eq!(
        outcome.status,
        crate::engine::RebaseOutcomeStatus::Completed
    );

    let base_after = rev(&root, "refs/heads/stack-base");
    let tip_after = rev(&root, "refs/heads/stack-tip");
    assert_ne!(base_after, base_before);
    assert_ne!(tip_after, tip_before);

    // Undo restores both stack-base and stack-tip.
    let undone = undo_latest(&root, false).unwrap();
    assert!(undone.pre_undo_seq.is_some());
    assert_eq!(rev(&root, "refs/heads/stack-base"), base_before);
    assert_eq!(rev(&root, "refs/heads/stack-tip"), tip_before);

    // Redo restores both rebased branch tips.
    let redone = undo_latest(&root, false).unwrap();
    assert!(redone.pre_undo_seq.is_some());
    assert_eq!(rev(&root, "refs/heads/stack-base"), base_after);
    assert_eq!(rev(&root, "refs/heads/stack-tip"), tip_after);
}

#[test]
fn unified_pre_op_snapshot_cherry_pick_undo_and_redo() {
    let (_dir, root) = fresh_repo();
    let path = root.to_str().unwrap();

    git_in(&root, &["switch", "-q", "-c", "feat"]);
    let pick_oid = commit(&root, "picked.txt", "picked\n");
    git_in(&root, &["switch", "-q", "main"]);
    let main_before = rev(&root, "HEAD");

    GitWriter::cherry_pick(path, &[pick_oid], false, false, None).unwrap();
    let main_after = rev(&root, "HEAD");
    assert_ne!(main_after, main_before);
    assert!(root.join("picked.txt").exists());

    // Undo restores main before cherry-pick.
    let undone = undo_latest(&root, false).unwrap();
    assert!(undone.pre_undo_seq.is_some());
    assert_eq!(rev(&root, "HEAD"), main_before);
    assert!(!root.join("picked.txt").exists());

    // Redo restores cherry-picked commit and file.
    let redone = undo_latest(&root, false).unwrap();
    assert!(redone.pre_undo_seq.is_some());
    assert_eq!(rev(&root, "HEAD"), main_after);
    assert!(root.join("picked.txt").exists());
}

#[test]
fn unified_pre_op_snapshot_delete_branch_undo_and_redo() {
    let (_dir, root) = fresh_repo();
    let path = root.to_str().unwrap();

    git_in(&root, &["switch", "-q", "-c", "old-feat"]);
    let old_tip = commit(&root, "old.txt", "old\n");
    git_in(&root, &["switch", "-q", "main"]);

    GitWriter::delete_branch(path, "old-feat", true).unwrap();
    assert!(git_text(&root, &["rev-parse", "--verify", "refs/heads/old-feat"]).is_err());

    // Undo restores the deleted branch at its exact tip.
    let undone = undo_latest(&root, false).unwrap();
    assert!(undone.pre_undo_seq.is_some());
    assert_eq!(rev(&root, "refs/heads/old-feat"), old_tip);

    // Redo deletes the branch again.
    let redone = undo_latest(&root, false).unwrap();
    assert!(redone.pre_undo_seq.is_some());
    assert!(git_text(&root, &["rev-parse", "--verify", "refs/heads/old-feat"]).is_err());
}

#[test]
fn unified_pre_op_snapshot_dirty_worktree_refusal_leaves_state_untouched() {
    let (_dir, root) = fresh_repo();
    let path = root.to_str().unwrap();

    std::fs::write(root.join("a.txt"), "committed\n").unwrap();
    git_in(&root, &["add", "--", "a.txt"]);
    GitWriter::commit_with_options(
        path,
        "commit one",
        false,
        crate::engine::git_writer::SecretPolicy::Enforce,
        true,
        None,
        None,
        crate::engine::git_writer::FixupMode::Standard,
        None,
        crate::engine::git_writer::CommitOptions::default(),
    )
    .unwrap();

    // Dirty the worktree after the commit.
    std::fs::write(root.join("a.txt"), "uncommitted local edit\n").unwrap();
    let before = state(&root);

    let err = undo_latest(&root, false).unwrap_err();
    assert!(
        err.message().to_lowercase().contains("uncommitted changes"),
        "expected dirty-worktree refusal, got: {}",
        err.message()
    );
    assert_eq!(
        err.kind(),
        crate::ipc_error::IpcErrorKind::RestoreWouldOverwrite
    );
    assert_eq!(state(&root), before);
}

#[test]
fn unified_pre_op_snapshot_lock_order_all_ops_and_undo() {
    let (_dir, root) = fresh_repo();
    let path = root.to_str().unwrap();

    // 1. commit + undo
    std::fs::write(root.join("a.txt"), "v2\n").unwrap();
    git_in(&root, &["add", "--", "a.txt"]);
    GitWriter::commit_with_options(
        path,
        "v2",
        false,
        crate::engine::git_writer::SecretPolicy::Enforce,
        true,
        None,
        None,
        crate::engine::git_writer::FixupMode::Standard,
        None,
        crate::engine::git_writer::CommitOptions::default(),
    )
    .unwrap();
    undo_latest(&root, false).unwrap();
    git_in(&root, &["reset", "-q", "--hard", "HEAD"]);

    // 2. branch delete (holds repo_mutation_lock) + undo
    git_in(&root, &["branch", "tmp-del"]);
    GitWriter::delete_branch(path, "tmp-del", true).unwrap();
    undo_latest(&root, false).unwrap();

    // 3. merge (holds repo_mutation_lock) + undo
    git_in(&root, &["switch", "-q", "-c", "merge-src"]);
    let src_oid = commit(&root, "m.txt", "m\n");
    git_in(&root, &["switch", "-q", "main"]);
    GitWriter::merge_branch(
        path,
        "merge-src",
        crate::engine::git_writer::MergeMode::Default,
        &mut |_| Ok(()),
    )
    .unwrap();
    undo_latest(&root, false).unwrap();

    // 4. cherry-pick + undo
    GitWriter::cherry_pick(path, &[src_oid], false, false, None).unwrap();
    undo_latest(&root, false).unwrap();

    // 5. reset + undo
    let c = commit(&root, "r.txt", "r\n");
    GitWriter::reset(path, crate::engine::ResetMode::Hard, &format!("{c}~1")).unwrap();
    undo_latest(&root, false).unwrap();

    // 6. rebase + undo
    git_in(&root, &["switch", "-q", "-c", "rb-src"]);
    let rb_c = commit(&root, "rb.txt", "rb\n");
    git_in(&root, &["switch", "-q", "main"]);
    let new_main = commit(&root, "main2.txt", "m2\n");
    git_in(&root, &["switch", "-q", "rb-src"]);
    GitWriter::execute_rebase_sequence_with_update_refs(
        path,
        &new_main,
        &[crate::engine::RebaseStep {
            commit_id: rb_c,
            action: crate::engine::RebaseActionKind::Pick,
        }],
        true,
    )
    .unwrap();
    undo_latest(&root, false).unwrap();
}

#[test]
fn unified_pre_op_snapshot_latency_under_budget() {
    let (_dir, root) = fresh_repo();
    let path = root.to_str().unwrap();

    // Warm up git binary once.
    GitWriter::record_op_snapshot(path, "warmup", None, None, &OpAsk::default()).unwrap();

    // 5 repeated runs on clean repo.
    let mut clean_ms = Vec::with_capacity(5);
    for i in 0..5 {
        let start = std::time::Instant::now();
        GitWriter::record_op_snapshot(path, &format!("clean-{i}"), None, None, &OpAsk::default())
            .unwrap();
        clean_ms.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    clean_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());

    // 5 repeated runs on small dirty repo (3 modified files).
    for idx in 0..3 {
        std::fs::write(
            root.join(format!("dirty_{idx}.txt")),
            format!("content {idx}\n"),
        )
        .unwrap();
    }
    git_in(
        &root,
        &["add", "--", "dirty_0.txt", "dirty_1.txt", "dirty_2.txt"],
    );
    git_in(&root, &["commit", "-q", "-m", "add dirty targets"]);
    for idx in 0..3 {
        std::fs::write(
            root.join(format!("dirty_{idx}.txt")),
            format!("modified {idx}\n"),
        )
        .unwrap();
    }

    let mut dirty_ms = Vec::with_capacity(5);
    for i in 0..5 {
        let start = std::time::Instant::now();
        GitWriter::record_op_snapshot(path, &format!("dirty-{i}"), None, None, &OpAsk::default())
            .unwrap();
        dirty_ms.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    dirty_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());

    eprintln!(
        "op-snapshot latency (5 runs) — clean: min={:.1}ms median={:.1}ms max={:.1}ms | small dirty: min={:.1}ms median={:.1}ms max={:.1}ms",
        clean_ms[0], clean_ms[2], clean_ms[4], dirty_ms[0], dirty_ms[2], dirty_ms[4]
    );
    let budget_ms = if cfg!(target_os = "windows") {
        500.0
    } else {
        150.0
    };
    assert!(
        clean_ms[2] < budget_ms,
        "clean repo median snapshot latency {:.1}ms exceeded {:.0}ms budget",
        clean_ms[2],
        budget_ms
    );
    assert!(
        dirty_ms[2] < budget_ms,
        "small dirty repo median snapshot latency {:.1}ms exceeded {:.0}ms budget",
        dirty_ms[2],
        budget_ms
    );
}

/// Commits what is staged, as the app does.
fn commit_staged(root: &Path, message: &str) -> Result<String, CommandError> {
    GitWriter::commit_with_options(
        root.to_str().unwrap(),
        message,
        false,
        crate::engine::git_writer::SecretPolicy::Enforce,
        true,
        None,
        None,
        crate::engine::git_writer::FixupMode::Standard,
        None,
        crate::engine::git_writer::CommitOptions::default(),
    )
}

fn read(root: &Path, name: &str) -> String {
    std::fs::read_to_string(root.join(name)).unwrap()
}

/// A file git only knows by name (`git add -N`) stops no operation, and its
/// content is in the snapshot.
#[test]
fn a_file_added_with_intent_to_add_stops_no_operation_and_is_kept() {
    let (_dir, root) = fresh_repo();
    let path = root.to_str().unwrap();
    git_in(&root, &["branch", "spare"]);
    std::fs::write(root.join("named.txt"), "only named\n").unwrap();
    git_in(&root, &["add", "-N", "--", "named.txt"]);
    std::fs::write(root.join("a.txt"), "staged\n").unwrap();
    git_in(&root, &["add", "--", "a.txt"]);
    let status = git_text(&root, &["status", "--porcelain=v1"]).unwrap();
    assert!(status.contains(" A named.txt"), "{status}");

    GitWriter::delete_branch(path, "spare", true).unwrap();
    assert_eq!(
        git_text(&root, &["status", "--porcelain=v1"]).unwrap(),
        status,
        "the real index is as it was"
    );
    commit_staged(&root, "one file").unwrap();
    assert_eq!(
        git_text(&root, &["show", "--name-only", "--format=", "HEAD"])
            .unwrap()
            .trim(),
        "a.txt"
    );

    undo_latest(&root, true).unwrap();
    assert_eq!(read(&root, "named.txt"), "only named\n");
    assert_eq!(read(&root, "a.txt"), "staged\n");
}

/// The undone commit added the file, so going back takes it off the disk; the
/// snapshot puts it back.
#[test]
fn undoing_a_quick_commit_leaves_its_new_files_on_disk() {
    let (_dir, root) = fresh_repo();
    std::fs::write(root.join("fresh.txt"), "new\n").unwrap();
    GitWriter::quick_commit(root.to_str().unwrap(), "all of it").unwrap();
    undo_latest(&root, false).unwrap();
    assert_eq!(read(&root, "fresh.txt"), "new\n");
    assert_eq!(
        git_text(&root, &["status", "--porcelain=v1"]).unwrap(),
        "A  fresh.txt\n"
    );
}

/// The number a write answers with is its own snapshot's, whatever is recorded
/// after it.
#[test]
fn a_write_names_the_snapshot_that_undoes_it() {
    let (_dir, root) = fresh_repo();
    let path = root.to_str().unwrap();
    git_in(&root, &["branch", "gone"]);
    let (_, seq) =
        GitWriter::noting_op_seq(|| GitWriter::delete_branch(path, "gone", true)).unwrap();
    GitWriter::record_op_snapshot(path, "git merge x", None, None, &OpAsk::default()).unwrap();
    let listed = GitWriter::list_op_snapshots(path, 10).unwrap();
    let own = listed
        .entries
        .iter()
        .find(|entry| Some(entry.seq) == seq)
        .unwrap();
    assert_eq!(own.command, "git branch -D gone");

    let (_, none) =
        GitWriter::noting_op_seq(|| GitWriter::create_branch(path, "made", None)).unwrap();
    assert_eq!(none, None, "nothing recorded, nothing to name");
}

/// What moved after the operation is listed, and the undo does not go over it
/// unless that list was agreed to.
#[test]
fn an_undo_lists_the_refs_that_changed_after_the_operation() {
    let (_dir, root) = fresh_repo();
    let path = root.to_str().unwrap();
    let base = rev(&root, "HEAD");
    std::fs::write(root.join("a.txt"), "mine\n").unwrap();
    git_in(&root, &["add", "--", "a.txt"]);
    commit_staged(&root, "mine").unwrap();
    let latest = || GitWriter::latest_op_snapshot(path).unwrap().unwrap();
    assert!(latest().result_known);
    assert!(
        latest().changed_since.is_empty(),
        "only the commit's own change"
    );

    let pulled = commit(&root, "pulled.txt", "theirs\n");
    git_in(&root, &["branch", "idea"]);
    let seen = latest();
    let since = |refname: &str, restored: Option<&String>| OpRefSince {
        refname: refname.to_string(),
        current_oid: Some(pulled.clone()),
        restored_oid: restored.cloned(),
    };
    assert_eq!(
        seen.changed_since,
        [
            since("refs/heads/idea", None),
            since("refs/heads/main", Some(&base)),
        ]
    );

    let mut plan = OpUndoPlan {
        seq: seen.seq,
        expected_refs: seen.expected_refs,
        confirm_dirty: false,
        reviewed_since: Some(Vec::new()),
    };
    let before = state(&root);
    let error = GitWriter::undo_op_snapshot_with_gate(path, &plan, &mut |_| Ok(())).unwrap_err();
    assert!(
        error.message().contains("changed since"),
        "{}",
        error.message()
    );
    assert_eq!(state(&root), before);

    plan.reviewed_since = Some(seen.changed_since);
    GitWriter::undo_op_snapshot_with_gate(path, &plan, &mut |_| Ok(())).unwrap();
    assert_eq!(rev(&root, "HEAD"), base);
}

/// Nobody saw an agent's command end, so its own change is listed too.
#[test]
fn an_operation_without_a_recorded_result_lists_every_ref_it_would_change() {
    let (_dir, root) = fresh_repo();
    let path = root.to_str().unwrap();
    GitWriter::record_op_snapshot(path, "git commit", None, None, &OpAsk::default()).unwrap();
    commit(&root, "b.txt", "b\n");
    let latest = GitWriter::latest_op_snapshot(path).unwrap().unwrap();
    assert!(!latest.result_known);
    assert_eq!(latest.changed_since.len(), 1);
    assert_eq!(latest.changed_since[0].refname, "refs/heads/main");
}

/// The edits a person agreed to lose are gone from the disk when the undo fails
/// later on. The snapshot taken before it has them, so it stays and is named.
#[cfg(unix)]
#[test]
fn a_failed_undo_keeps_the_changes_it_discarded() {
    let mut fixture = after_an_operation();
    let root = fixture.root.clone();
    let path = root.to_str().unwrap().to_string();
    std::fs::write(root.join("b.txt"), "only here\n").unwrap();
    fixture.plan.confirm_dirty = true;
    let lane = root.parent().unwrap().join("lane");
    on_checkout(
        &root,
        1,
        &format!("git worktree add -q '{}' main", lane.display()),
    );
    let error = undo(&fixture, &mut |_| Ok(())).unwrap_err();
    assert_eq!(read(&root, "b.txt"), "b\n", "the edit is off the disk");

    let kept = GitWriter::list_op_snapshots(&path, 1)
        .unwrap()
        .entries
        .remove(0);
    let stash = kept.stash_oid.unwrap();
    assert!(
        error.message().contains(&kept.op_ref) && error.message().contains(&stash),
        "{}",
        error.message()
    );
    git_in(&root, &["stash", "apply", "-q", "--index", &stash]);
    assert_eq!(read(&root, "b.txt"), "only here\n");
}

/// Undone, a commit that concluded a merge would leave the merged changes
/// without the merge. So it is refused, and no Undo is offered for it.
#[test]
fn a_commit_that_concludes_a_merge_is_not_undone() {
    let (_dir, root) = fresh_repo();
    git_in(&root, &["switch", "-q", "-c", "side"]);
    commit(&root, "a.txt", "side\n");
    git_in(&root, &["switch", "-q", "main"]);
    commit(&root, "a.txt", "main\n");
    git_captured(&root, &["merge", "side"]).unwrap();
    assert!(root.join(".git/MERGE_HEAD").exists());
    std::fs::write(root.join("a.txt"), "both\n").unwrap();
    git_in(&root, &["add", "--", "a.txt"]);

    let (_, seq) = GitWriter::noting_op_seq(|| commit_staged(&root, "merge side")).unwrap();
    assert_eq!(seq, None);
    rev(&root, "HEAD^2");
    let before = state(&root);
    let error = undo_latest(&root, true).unwrap_err();
    assert!(
        error.message().contains("while a merge was in progress"),
        "{}",
        error.message()
    );
    assert_eq!(state(&root), before);
}
