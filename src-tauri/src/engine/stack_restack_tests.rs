// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::super::post_land_restack::tests::{form, Repo, FREE};
use super::*;
use std::cell::RefCell;

/// `feat/a` and `feat/b` on `main`, which has moved on, with an archive, a
/// locked branch and a backup pointing into the same commits.
fn stacked() -> (Repo, String) {
    let repo = Repo::new();
    let base = repo.tip("main");
    repo.child("feat/a", "main");
    repo.cut("archive/a-old", "feat/a");
    repo.cut("kept/a", "feat/a");
    repo.git(&["config", "--add", "waylode.lockedBranch", "kept/*"]);
    repo.child("feat/b", "feat/a");
    repo.cut("feat/b-backup", "feat/b");
    repo.commit("main", "later.txt", "later\n");
    (repo, base)
}

fn left_out(branches: &[LeftOutBranch]) -> Vec<&str> {
    branches.iter().map(|b| b.branch.as_str()).collect()
}

/// `git replay --contained` moved all five.
#[test]
fn only_the_branches_of_the_stack_move_and_the_answer_names_both_kinds() {
    let (repo, base) = stacked();
    let kept = ["archive/a-old", "kept/a", "feat/b-backup"];
    let before: Vec<String> = kept.iter().map(|b| repo.tip(b)).collect();
    let old = [repo.tip("feat/a"), repo.tip("feat/b")];
    let (files_a, files_b) = (repo.files("feat/a"), repo.files("feat/b"));

    let plan = plan(repo.path(), "feat/b", "main", &base).unwrap();
    assert_eq!(repo.tip("feat/b"), old[1], "planning changes nothing");
    let done = apply(repo.arg(), repo.path(), &plan, &FREE).unwrap();

    let moved: Vec<&str> = done.moved.iter().map(|m| m.branch.as_str()).collect();
    assert_eq!(moved, ["feat/a", "feat/b"]);
    assert_eq!(left_out(&done.left_out), kept);
    assert!(done.left_out[2]
        .why
        .contains("marks the same commit as 'feat/b'"));
    for (branch, before) in kept.iter().zip(&before) {
        assert_eq!(&repo.tip(branch), before, "{branch}");
    }
    assert_eq!(repo.git(&["rev-parse", "feat/a^"]), repo.tip("main"));
    assert_eq!(repo.git(&["rev-parse", "feat/b^"]), repo.tip("feat/a"));
    for (branch, mut files) in [("feat/a", files_a), ("feat/b", files_b)] {
        files.insert("later.txt".to_string(), "later".to_string());
        assert_eq!(repo.files(branch), files, "{branch}");
    }
    // Both old tips were kept before either branch moved.
    let kept_by = repo.git(&["for-each-ref", "--format=%(refname)", "refs/gitpulse/ops"]);
    let snapshot = kept_by.lines().last().expect("an undo snapshot");
    for tip in &old {
        assert!(is_ancestor(repo.path(), tip, snapshot).unwrap());
    }
}

/// Every command is shown before it runs, as the value that runs, and none
/// carries `--contained`. A refusal at any of them leaves both branches alone.
#[test]
fn the_gate_sees_every_command_and_can_stop_each() {
    let forms = [
        "git replay --ref-action=print --onto <oid> <oid>..<head>",
        "git replay --ref-action=print --onto <oid> <oid>..<head>",
        "git update-ref --stdin",
        "git update-ref --stdin",
        "git update-index -q --refresh",
        "git read-tree -m -u <oid> <oid>",
        "git update-index -q --refresh",
        "git read-tree -m -u <oid> <oid>",
    ];
    for refuse in 0..=forms.len() {
        let (repo, base) = stacked();
        repo.worktree("feat/a");
        let before = (repo.tip("feat/a"), repo.tip("feat/b"));
        let plan = plan(repo.path(), "feat/b", "main", &base).unwrap();
        let asked = RefCell::new(Vec::new());
        let result = apply(
            repo.arg(),
            repo.path(),
            &plan,
            &Checks {
                auto_resolve: false,
                gate: &|command| {
                    assert!(command.host().is_some(), "{command:?}");
                    asked.borrow_mut().push(form(command));
                    match asked.borrow().len() == refuse + 1 {
                        true => Err("not allowed here".to_string()),
                        false => Ok(()),
                    }
                },
                worktree_free: &|_| Ok(()),
            },
        );
        if refuse == forms.len() {
            result.unwrap();
            assert_eq!(asked.into_inner(), forms);
        } else {
            // Of a cascade, some branches can have moved before: this one has not.
            let at = ["feat/a", "feat/b"].get(refuse).copied();
            let at = at.unwrap_or("feat/a', 'feat/b");
            assert_eq!(
                result.unwrap_err().message(),
                format!(
                    "'feat/b' was not restacked, and nothing was changed: policy stopped it at \
                     '{at}': not allowed here"
                )
            );
            assert_eq!((repo.tip("feat/a"), repo.tip("feat/b")), before);
        }
    }
}

/// The refs move in the repository and the files in the linked worktree, and the policy
/// can say something else about each. A command that git then starts anywhere but where
/// it was judged fails this too, see `same_folder`.
#[test]
fn every_command_is_judged_where_it_runs_and_marked_for_the_app_alone() {
    use crate::harness::host_route::app_route_for_tests;
    use crate::harness::{same_folder, HostRoute};
    let (repo, base) = stacked();
    let linked = repo.worktree("feat/a").canonicalize().unwrap();
    let main = repo.path().canonicalize().unwrap();
    let plan = plan(repo.path(), "feat/b", "main", &base).unwrap();
    let asked = RefCell::new(Vec::new());
    let checks = Checks {
        auto_resolve: false,
        gate: &|command| {
            let at = command.root(repo.arg())?;
            same_folder::judged(&command.full()[1..], at);
            assert_eq!(
                app_route_for_tests().marks(command),
                cfg!(feature = "gui"),
                "{command:?}"
            );
            assert!(!HostRoute::Unmarked.marks(command), "{command:?}");
            let at = Path::new(at).canonicalize().unwrap();
            asked.borrow_mut().push((form(command), at));
            Ok(())
        },
        worktree_free: &|_| Ok(()),
    };
    apply(repo.arg(), repo.path(), &plan, &checks).unwrap();
    let replay = "git replay --ref-action=print --onto <oid> <oid>..<head>";
    let refs = "git update-ref --stdin";
    let refresh = "git update-index -q --refresh";
    let read = "git read-tree -m -u <oid> <oid>";
    let in_main = [replay, replay, refs, refs].map(|line| (line.to_string(), main.clone()));
    let in_linked = [refresh, read, refresh, read].map(|line| (line.to_string(), linked.clone()));
    assert_eq!(asked.into_inner(), [in_main, in_linked].concat());
}

/// A lower branch that may not move stops the whole restack, and is named.
#[test]
fn a_lower_branch_that_cannot_move_refuses_the_restack_by_name() {
    type Arrange = fn(&Repo);
    let cases: [(&str, Arrange); 3] = [
        ("uncommitted changes", |repo| {
            let at = repo.worktree("feat/a");
            std::fs::write(at.join("notes.txt"), "mine").unwrap();
        }),
        ("claude:busy", |repo| {
            crate::engine::agent_bus::register_or_update_lane(
                repo.arg(),
                "claude:busy",
                "feat/a",
                None,
                &[],
                &[],
                &[],
            )
            .unwrap();
        }),
        ("conflict", |repo| {
            let name = "feat-a.txt";
            repo.commit("main", name, "something else\n");
        }),
    ];
    for (why, arrange) in cases {
        let (repo, base) = stacked();
        arrange(&repo);
        let before = (repo.tip("feat/a"), repo.tip("feat/b"));
        let plan = plan(repo.path(), "feat/b", "main", &base).unwrap();
        let refused = apply(repo.arg(), repo.path(), &plan, &FREE).unwrap_err();
        for told in ["feat/a", why, "nothing was changed"] {
            assert!(refused.message().contains(told), "{told}: {refused:?}");
        }
        assert_eq!((repo.tip("feat/a"), repo.tip("feat/b")), before, "{why}");
    }
}

#[test]
fn a_merge_commit_in_a_lower_branch_refuses_with_that_branchs_name() {
    let repo = Repo::new();
    let base = repo.tip("main");
    repo.child("side", "main");
    repo.child("feat/a", "main");
    let at = repo.worktree("feat/a");
    git_text(&at, &["merge", "-q", "--no-ff", "-m", "merge side", "side"]).unwrap();
    repo.child("feat/b", "feat/a");
    repo.commit("main", "later.txt", "later\n");
    let refused = plan(repo.path(), "feat/b", "main", &base).unwrap_err();
    for told in ["'feat/a' contains the merge commit", "--rebase-merges"] {
        assert!(refused.message().contains(told), "{told}: {refused:?}");
    }
}

#[test]
fn the_commands_to_do_it_by_hand_are_quoted_for_a_shell() {
    let repo = Repo::new();
    let base = repo.tip("main");
    let below = repo.child("x;y", "main");
    repo.child("top", "x;y");
    repo.child("side", "main");
    repo.child("a&b", "main");
    repo.git(&["checkout", "-q", "a&b"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge side", "side"]);
    repo.git(&["checkout", "-q", "main"]);
    let remote = tempfile::tempdir().unwrap();
    let at = remote.path().to_str().unwrap();
    crate::engine::git_cli::git_global(&["init", "-q", "--bare", at]).unwrap();
    repo.git(&["remote", "add", "origin", at]);
    repo.git(&["push", "-q", "origin", "x;y"]);
    repo.commit("main", "later.txt", "later\n");
    let refused = plan(repo.path(), "top", "main", &base).unwrap_err();
    for command in [
        format!("--onto main {} 'x;y'`", short(&base)),
        format!("--onto 'x;y' {} top`", short(&below)),
    ] {
        assert!(
            refused.message().contains(&command),
            "{command}: {refused:?}"
        );
    }

    let refused = plan(repo.path(), "a&b", "x;y", &base).unwrap_err();
    let command = format!("--onto 'x;y' {} 'a&b'`", short(&base));
    assert!(
        refused.message().contains(&command),
        "{command}: {refused:?}"
    );
}

/// Three branches, the middle one in a worktree of its own. Uncommitted work
/// there used to be allowed when it did not overlap; now it stops the restack, as
/// it does in automatic mode.
#[test]
fn a_stack_of_three_moves_with_its_checkout_and_its_recorded_bases() {
    let repo = Repo::new();
    let base = repo.tip("main");
    let stack = [("b1", "main"), ("b2", "b1"), ("b3", "b2")];
    for (branch, from) in stack {
        repo.child(branch, from);
        GitWriter::set_stack_parent(repo.path(), branch, from, Some(&repo.tip(from))).unwrap();
    }
    repo.commit("main", "later.txt", "later\n");
    let at = repo.worktree("b2");
    std::fs::write(at.join("notes.txt"), "mine\n").unwrap();
    let old: Vec<String> = stack.iter().map(|(branch, _)| repo.tip(branch)).collect();
    let run = || {
        let plan = plan(repo.path(), "b3", "main", &base).unwrap();
        apply(repo.arg(), repo.path(), &plan, &FREE)
    };
    assert!(run().unwrap_err().message().contains("'b2'"));
    let unmoved: Vec<String> = stack.iter().map(|(branch, _)| repo.tip(branch)).collect();
    assert_eq!(unmoved, old);

    std::fs::remove_file(at.join("notes.txt")).unwrap();
    assert_eq!(run().unwrap().moved.len(), 3);
    let recorded = GitWriter::read_stack_metadata(repo.path()).unwrap();
    for (branch, parent) in stack {
        assert_eq!(
            repo.git(&["rev-parse", &format!("{branch}^")]),
            repo.tip(parent)
        );
        assert_eq!(
            recorded[branch].base_oid.as_deref(),
            Some(repo.tip(parent).as_str())
        );
    }
    assert!(at.join("later.txt").exists() && at.join("b2.txt").exists());
    assert_eq!(git_text(&at, &["status", "--porcelain"]).unwrap(), "");
}

/// What a person can see of a checkout, and what the stack knows.
fn everything(repo: &Repo) -> [String; 5] {
    let stacks = GitWriter::read_stack_metadata(repo.path()).unwrap();
    let stacks: BTreeMap<_, _> = stacks
        .into_iter()
        .map(|(branch, meta)| (branch, (meta.parent_branch, meta.base_oid)))
        .collect();
    [
        repo.git(&["for-each-ref", "refs/heads"]),
        repo.git(&["ls-files", "-s"]),
        repo.git(&["status", "--porcelain", "--branch"]),
        repo.git(&["diff", "HEAD"]),
        format!("{stacks:?}"),
    ]
}

/// `feat/a` and `feat/b` as the stack knows them, `feat/b` checked out here with work
/// that is not committed: staged, changed, and new.
fn with_work_in_progress() -> (Repo, String) {
    let (repo, base) = stacked();
    let a = repo.tip("feat/a");
    GitWriter::set_stack_parent(repo.path(), "feat/a", "main", Some(&base)).unwrap();
    GitWriter::set_stack_parent(repo.path(), "feat/b", "feat/a", Some(&a)).unwrap();
    repo.git(&["checkout", "-q", "feat/b"]);
    std::fs::write(repo.path().join("staged.txt"), "staged\n").unwrap();
    repo.git(&["add", "staged.txt"]);
    std::fs::write(repo.path().join("feat-b.txt"), "changed\n").unwrap();
    std::fs::write(repo.path().join("new.txt"), "new\n").unwrap();
    (repo, base)
}

/// A restack by hand can be undone like one after a landing, in the checkout the
/// person works in too, and the stack knows afterwards what it knew before.
#[test]
fn a_restack_by_hand_names_its_backup_and_can_be_undone() {
    use super::super::post_land_restack::{records, undo};
    let (repo, base) = with_work_in_progress();
    let before = everything(&repo);
    let shown = plan(repo.path(), "feat/b", "main", &base).unwrap();
    let done = apply(repo.arg(), repo.path(), &shown, &FREE).unwrap();
    assert_eq!(done.note, None);
    assert_ne!(everything(&repo), before);
    assert_eq!(repo.git(&["show", ":staged.txt"]), "staged");

    let record = records(repo.path()).unwrap().remove(0);
    assert!(record.by_hand && record.finished && !record.interrupted);
    assert_eq!(done.record_id.as_ref(), Some(&record.id));
    assert_eq!(done.backup.as_ref(), Some(&record.snapshot_ref));
    for step in &shown.moves {
        assert!(is_ancestor(repo.path(), &step.old_tip, &record.snapshot_ref).unwrap());
    }

    let undone = undo(repo.arg(), repo.path(), &record.id, &FREE).unwrap();
    assert!(undone.undone, "{undone:?}");
    assert_eq!(everything(&repo), before);

    // Nothing to do leaves nothing to undo.
    let on_it = plan(repo.path(), "feat/b", "feat/a", &repo.tip("feat/a")).unwrap();
    let done = apply(repo.arg(), repo.path(), &on_it, &FREE).unwrap();
    assert_eq!((done.record_id, done.backup), (None, None));
    assert_eq!(records(repo.path()).unwrap().len(), 1);
}

/// "Restack onto…" puts a branch on another parent than the recorded one. The undo used
/// to leave the new parent recorded with the old start, and the next restack then left
/// out what the branch has from its real parent.
#[test]
fn undo_gives_back_the_parent_that_was_recorded() {
    use super::super::post_land_restack::undo;
    let (repo, _) = with_work_in_progress();
    let before = everything(&repo);
    let shown = plan(repo.path(), "feat/b", "main", &repo.tip("feat/a")).unwrap();
    let done = apply(repo.arg(), repo.path(), &shown, &FREE).unwrap();
    let recorded = GitWriter::read_stack_metadata(repo.path()).unwrap();
    assert_eq!(recorded["feat/b"].parent_branch, "main");
    let id = done.record_id.unwrap();
    assert!(undo(repo.arg(), repo.path(), &id, &FREE).unwrap().undone);
    assert_eq!(everything(&repo), before);
}

/// A start at the branch's own tip leaves nothing to copy. The branch would go to the
/// target without its commits, and the question said it had none of its own.
#[test]
fn a_start_at_the_tip_is_refused_unless_the_target_has_the_commits() {
    let (repo, base) = stacked();
    let tip = repo.tip("feat/a");
    let refused = plan(repo.path(), "feat/a", "main", &tip).unwrap_err();
    for told in ["nothing was changed", "its own newest commit", "left out"] {
        assert!(refused.message().contains(told), "{told}: {refused:?}");
    }
    assert_eq!(repo.tip("feat/a"), tip);

    // Landed as a squash, and `main` has moved on since.
    repo.git(&["merge", "-q", "--squash", "feat/a"]);
    repo.git(&["commit", "-q", "-m", "feat/a (squashed)"]);
    repo.commit("main", "even-later.txt", "even later\n");
    let landed = plan(repo.path(), "feat/a", "main", &tip).unwrap();
    assert!(landed.only_moves_along(), "{landed:?}");

    // Whatever form the start has, the plan names it in full.
    let short = plan(repo.path(), "feat/b", "main", &base[..12]).unwrap();
    assert_eq!(short.base, base);
}

/// Killed after the branches moved and before the checkout did. HEAD is new and the
/// files are old then, and a commit there would take the landed work out again. That
/// used to leave no trace.
#[test]
fn a_restack_by_hand_that_is_killed_is_reported_and_can_be_undone() {
    use super::super::post_land_restack::{records, undo};
    let (repo, base) = with_work_in_progress();
    let before = everything(&repo);
    let shown = plan(repo.path(), "feat/b", "main", &base).unwrap();
    crate::engine::git_writer::CRASH_AFTER_REFS.set(true);
    let crash = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        apply(repo.arg(), repo.path(), &shown, &FREE)
    }));
    assert!(crash.is_err());
    let staged = repo.git(&["diff", "--cached", "--name-status"]);
    assert!(staged.contains("D\tlater.txt"), "{staged}");

    let found = records(repo.path()).unwrap().remove(0);
    assert!(found.interrupted && found.by_hand, "{found:?}");
    assert_eq!(found.steps.len(), 2);
    let undone = undo(repo.arg(), repo.path(), &found.id, &FREE).unwrap();
    assert!(undone.undone, "{undone:?}");
    assert_eq!(everything(&repo), before);
}

/// The branches have moved, and only then the stack's record cannot be written. That
/// was an error, and the view put "No branch was moved." behind it.
#[cfg(unix)]
#[test]
fn a_failure_after_the_move_is_a_note_and_not_a_refusal() {
    use super::super::post_land_restack::tests::wrapped_git;
    let (repo, base) = with_work_in_progress();
    let old = repo.tip("feat/b");
    let shown = plan(repo.path(), "feat/b", "main", &base).unwrap();
    // When the checkout follows, the branches have moved. Any earlier, and it is refused:
    // what the stack knew before is read then, for the undo.
    let (_dir, path) = wrapped_git(&format!(
        r#"case " $* " in *" read-tree "*) echo "not json" > '{}';; esac"#,
        repo.path().join(".git/gitpulse/stacks.json").display()
    ));
    let done = crate::engine::git_cli::with_test_git_path(&path, || {
        apply(repo.arg(), repo.path(), &shown, &FREE)
    })
    .unwrap();
    assert_ne!(repo.tip("feat/b"), old);
    assert_eq!(done.moved.len(), 2);
    let note = done.note.expect("it says what is missing");
    assert!(note.contains("could not be recorded"), "{note}");
    assert!(done.record_id.is_some() && done.backup.is_some());
}

/// The checkout cannot follow, and the branches cannot be put back either. The answer
/// names the ones that are on new commits, and the record takes them back.
#[cfg(unix)]
#[test]
fn a_rollback_that_failed_says_which_branches_moved() {
    use super::super::post_land_restack::{records, tests::wrapped_git, undo};
    for stuck in [true, false] {
        let (repo, base) = with_work_in_progress();
        let before = everything(&repo);
        let shown = plan(repo.path(), "feat/b", "main", &base).unwrap();
        let (dir, path) = wrapped_git(
            r#"case " $* " in
*" read-tree "*) exit 128;;
*" update-ref --stdin"*) if [ -e "$here/moved" ] && [ -e "$here/stuck" ]; then exit 1; fi; : > "$here/moved";;
esac"#,
        );
        if stuck {
            std::fs::write(dir.path().join("stuck"), "").unwrap();
        }
        let told = crate::engine::git_cli::with_test_git_path(&path, || {
            apply(repo.arg(), repo.path(), &shown, &FREE).unwrap_err()
        });
        let told = told.message();
        let found = records(repo.path()).unwrap();
        if !stuck {
            assert!(told.contains("No branch was moved."), "{told}");
            assert!(found.is_empty(), "{found:?}");
            assert_eq!(everything(&repo), before);
            continue;
        }
        assert!(told.contains("rollback was incomplete"), "{told}");
        assert!(told.contains("feat/a, feat/b."), "{told}");
        assert!(told.contains(&found[0].snapshot_ref), "{told}");
        let undone = undo(repo.arg(), repo.path(), &found[0].id, &FREE).unwrap();
        assert!(undone.undone, "{undone:?}");
        assert_eq!(everything(&repo), before);
    }
}

/// A plan goes stale when a branch moves between showing and applying it.
#[test]
fn a_stale_plan_is_refused() {
    let (repo, base) = stacked();
    let plan = plan(repo.path(), "feat/b", "main", &base).unwrap();
    let moved = repo.commit("feat/a", "more.txt", "more\n");
    let refused = apply(repo.arg(), repo.path(), &plan, &FREE).unwrap_err();
    assert!(
        refused.message().contains("'feat/a' moved meanwhile"),
        "{refused:?}"
    );
    assert_eq!(repo.tip("feat/a"), moved);
}

/// Without `git replay --ref-action` nothing is restacked. There used to be a
/// `git rebase` in its place, which wrote main's version over an ignored file.
#[cfg(unix)]
#[test]
fn a_git_without_replay_refuses_and_leaves_an_ignored_file_as_it_was() {
    let script = r#"case " $* " in *" replay "*) echo "git: 'replay' is not a git command." >&2; exit 1;; esac
case " $* " in *" rebase "*|*" update-ref "*|*" read-tree "*) echo "$*" >> "$here/ran";; esac"#;
    let (repo, base) = with_an_ignored_file_that_main_brings();
    let before = (repo.tip("feat/a"), repo.git(&["status", "--porcelain"]));
    let (dir, path) = super::super::post_land_restack::tests::wrapped_git(script);
    let refused = crate::engine::git_cli::with_test_git_path(&path, || {
        plan(repo.path(), "feat/a", "main", &base).unwrap_err()
    });
    let program = dir.path().join("git").display().to_string();
    for told in [
        "nothing was changed",
        "git replay --ref-action",
        "Git 2.53",
        "git version",
        "git rebase --onto",
        program.as_str(),
    ] {
        assert!(refused.message().contains(told), "{told}: {refused:?}");
    }
    assert!(!dir.path().join("ran").exists());
    let after = (repo.tip("feat/a"), repo.git(&["status", "--porcelain"]));
    assert_eq!(after, before);
    let mine = std::fs::read_to_string(repo.path().join("local.cfg")).unwrap();
    assert_eq!(mine, "mine, ignored\n");
}

/// `feat/a` checked out here, with an ignored `local.cfg`, which main now has too.
fn with_an_ignored_file_that_main_brings() -> (Repo, String) {
    let repo = Repo::new();
    let base = repo.tip("main");
    repo.child("feat/a", "main");
    repo.commit("main", "local.cfg", "from main\n");
    repo.git(&["checkout", "-q", "feat/a"]);
    std::fs::write(repo.path().join(".git/info/exclude"), "local.cfg\n").unwrap();
    std::fs::write(repo.path().join("local.cfg"), "mine, ignored\n").unwrap();
    (repo, base)
}

#[test]
fn an_ignored_file_that_the_new_base_brings_is_not_overwritten() {
    let (repo, base) = with_an_ignored_file_that_main_brings();
    let tip = repo.tip("feat/a");
    let plan = plan(repo.path(), "feat/a", "main", &base).unwrap();
    let refused = apply(repo.arg(), repo.path(), &plan, &FREE).unwrap_err();
    assert!(refused.message().contains("local.cfg"), "{refused:?}");
    assert_eq!(repo.tip("feat/a"), tip);
    let mine = std::fs::read_to_string(repo.path().join("local.cfg")).unwrap();
    assert_eq!(mine, "mine, ignored\n");
}

/// The Restack button used to move these without a word. A pushed branch below
/// the one asked for refuses all of it: left behind, it would fall out of the stack.
#[test]
fn a_pushed_branch_is_refused_with_the_commands_to_do_it_by_hand() {
    for (pushed, top) in [
        ("feat/a", "feat/b"),
        ("feat/b", "feat/b"),
        ("feat/a", "feat/a"),
    ] {
        let (repo, base) = stacked();
        let remote = tempfile::tempdir().unwrap();
        let at = remote.path().to_str().unwrap();
        crate::engine::git_cli::git_global(&["init", "-q", "--bare", at]).unwrap();
        repo.git(&["remote", "add", "origin", at]);
        repo.git(&["push", "-q", "origin", pushed]);
        let refused = plan(repo.path(), top, "main", &base).unwrap_err();
        let a = repo.tip("feat/a");
        let mut command = format!(
            "`git rebase --no-update-refs --onto main {} feat/a`",
            short(&base)
        );
        if top == "feat/b" {
            let then = format!(
                ", then `git rebase --no-update-refs --onto feat/a {} feat/b`",
                short(&a)
            );
            command.push_str(&then);
        }
        let named = format!("'{pushed}' is already pushed, to origin/{pushed}");
        for told in [
            named.as_str(),
            command.as_str(),
            "git push --force-with-lease",
            "Waylode never does that",
            "nothing was changed",
        ] {
            assert!(refused.message().contains(told), "{told}: {refused:?}");
        }

        // What it says does the same as the button would, even where Git is set to
        // move every branch along: a locked one and a backup stay.
        repo.git(&["config", "rebase.updateRefs", "true"]);
        let kept = ["archive/a-old", "kept/a", "feat/b-backup"];
        let before = kept.map(|branch| repo.tip(branch));
        let files = repo.files(top);
        for line in refused
            .message()
            .split('`')
            .filter(|part| part.starts_with("git rebase"))
        {
            let args: Vec<&str> = line.split(' ').skip(1).collect();
            repo.git(&args);
        }
        repo.git(&["checkout", "-q", "main"]);
        assert_eq!(kept.map(|branch| repo.tip(branch)), before);
        assert!(is_ancestor(repo.path(), "main", top).unwrap());
        assert!(files.keys().all(|file| repo.files(top).contains_key(file)));
        if top == "feat/b" {
            assert_eq!(repo.git(&["rev-parse", "feat/b^"]), repo.tip("feat/a"));
        }
    }
}

/// The branch is in a rebase in a worktree of its own, where the check of this
/// checkout does not see it.
#[test]
fn a_branch_that_is_being_rebased_elsewhere_is_refused() {
    let (repo, base) = stacked();
    repo.commit("feat/a", "base.txt", "theirs\n");
    repo.commit("main", "base.txt", "ours\n");
    let shown = plan(repo.path(), "feat/a", "main", &base).unwrap();
    let at = repo.worktree("feat/a");
    restack_facts::tests::stop_rebase(&at, &["--merge"]);
    let tip = repo.tip("feat/a");
    let refused = plan(repo.path(), "feat/a", "main", &base).unwrap_err();
    assert!(refused.message().contains("a rebase in"), "{refused:?}");
    // The rebase started after the plan was shown.
    let refused = apply(repo.arg(), repo.path(), &shown, &FREE).unwrap_err();
    assert!(refused.message().contains("a rebase in"), "{refused:?}");
    assert_eq!(repo.tip("feat/a"), tip);
    git_text(&at, &["rebase", "--abort"]).unwrap();
    assert_eq!(repo.tip("feat/a"), tip);
}

/// What the question shows: the commits below that are not copied, unless main
/// has the same change, the signatures that are lost, and Git notes.
#[test]
fn the_plan_says_what_is_lost() {
    let repo = Repo::new();
    let landed = repo.tip("feat/parent");
    let lost = repo.commit("feat/parent", "handed-over.txt", "a2\n");
    repo.child("feat/a", "feat/parent");
    repo.commit("main", "later.txt", "later\n");
    repo.git(&["cherry-pick", &landed]);
    let quiet = plan(repo.path(), "feat/a", "main", &landed).unwrap();
    assert_eq!(quiet.warnings, Vec::<String>::new());

    restack_facts::tests::sign(&repo, "feat/a");
    repo.git(&["notes", "add", "-m", "a note", "feat/a"]);
    let told = plan(repo.path(), "feat/a", "main", &lost).unwrap().warnings;
    assert_eq!(told.len(), 3, "{told:?}");
    assert!(told[0].contains("feat/parent: handed-over.txt"), "{told:?}");
    assert!(!told[0].contains("feat/parent: parent.txt"), "{told:?}");
    assert!(told[1].contains("1 commit loses the signature"), "{told:?}");
    assert!(told[2].contains("notes"), "{told:?}");
}

/// Said only when it is true: both landed as one commit, or one of them did not.
#[test]
fn a_squash_is_only_named_as_the_reason_when_it_is_one() {
    for whole in [true, false] {
        let repo = Repo::new();
        let first = repo.tip("feat/parent");
        let second = repo.commit("feat/parent", "second.txt", "2\n");
        repo.child("feat/a", "feat/parent");
        repo.git(&[
            "merge",
            "-q",
            "--squash",
            if whole { &second } else { &first },
        ]);
        repo.git(&["commit", "-q", "-m", "landed"]);
        repo.commit("main", "later.txt", "later\n");
        let told = plan(repo.path(), "feat/a", "main", &second)
            .unwrap()
            .warnings;
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("feat/parent: second.txt"), "{told:?}");
        assert_eq!(told[0].contains("as after a squash"), whole, "{told:?}");
        assert_eq!(told[0].contains("never landed"), !whole, "{told:?}");
    }
}

fn agreed(plan: &StackRestackPlan) -> AgreedRestack {
    AgreedRestack {
        base: plan.base.clone(),
        onto_tip: plan.onto_tip.clone(),
        moves: plan.moves.clone(),
    }
}

/// The person agreed to what was shown. A branch that joined the range since, a
/// new base or another cut are something else.
#[test]
fn only_what_was_shown_is_done() {
    let (repo, base) = stacked();
    let planned = |base: &str| plan(repo.path(), "feat/b", "main", base).unwrap();
    let shown = agreed(&planned(&base));
    planned(&base).require_agreed(&shown).unwrap();
    let refused = |why: &str, now: StackRestackPlan| {
        let refused = now.require_agreed(&shown).unwrap_err();
        for told in [why, "since it was shown", "nothing was changed"] {
            assert!(refused.message().contains(told), "{told}: {refused:?}");
        }
    };
    let mut elsewhere = planned(&base);
    elsewhere.base = repo.tip("feat/parent");
    refused("where it was cut", elsewhere);
    repo.commit("main", "newer.txt", "newer\n");
    refused("'main'", planned(&base));
    repo.cut("feat/new", "feat/a");
    repo.commit("feat/b", "more.txt", "more\n");
    refused("what it would move", planned(&base));
}

/// Works out the stack above `branch` as the Stack view does.
fn cascade(repo: &Repo, branch: &str) -> Result<Vec<StackRestackPlan>, CommandError> {
    let stack = crate::commands::stack_hierarchy_for_repo(repo.arg()).unwrap();
    plan_with_above(repo.path(), &stack, branch, "main", None)
}

/// Does the shown plans one after the other, each only as it was shown.
fn run_shown(repo: &Repo, shown: &[StackRestackPlan]) {
    let mut moved: HashMap<String, String> = HashMap::new();
    for shown in shown {
        let mut agreed = agreed(shown);
        if let Some(tip) = moved.get(&shown.onto) {
            agreed.onto_tip = tip.clone();
        }
        let base =
            GitWriter::prepare_restack(repo.path(), &shown.branch, &shown.onto, Some(&agreed.base))
                .unwrap();
        let plan = plan(repo.path(), &shown.branch, &shown.onto, &base).unwrap();
        plan.require_agreed(&agreed).unwrap();
        let done = apply(repo.arg(), repo.path(), &plan, &FREE).unwrap();
        moved.extend(done.moved.into_iter().map(|m| (m.branch, m.new_tip)));
    }
}

fn names(plans: &[StackRestackPlan]) -> Vec<(&str, Vec<&str>)> {
    plans
        .iter()
        .map(|plan| {
            let moves = plan.moves.iter().map(|step| step.branch.as_str());
            (plan.branch.as_str(), moves.collect())
        })
        .collect()
}

/// A stack restacked by hand has a record for each step. Undoing the lower one first
/// left the upper branch on the copies of commits that no branch had any more.
#[test]
fn a_restack_with_a_later_one_on_top_is_undone_after_that_one() {
    use super::super::post_land_restack::{records, undo};
    let (repo, base) = with_work_in_progress();
    // The work in progress is not what this is about.
    repo.git(&["checkout", "-q", "-f", "main"]);
    std::fs::remove_file(repo.path().join("new.txt")).unwrap();
    GitWriter::set_stack_parent(repo.path(), "feat/a", "main", Some(&base)).unwrap();
    let before = everything(&repo);
    run_shown(&repo, &cascade(&repo, "feat/a").unwrap());
    let ids: Vec<String> = records(repo.path())
        .unwrap()
        .into_iter()
        .map(|record| record.id)
        .collect();
    let [upper, lower] = ids.as_slice() else {
        panic!("one record for each step: {ids:?}");
    };
    let refused = |why: &str| {
        let was = everything(&repo);
        let error = undo(repo.arg(), repo.path(), lower, &FREE).unwrap_err();
        assert_eq!(error.message(), format!("{why} Nothing was changed."));
        assert_eq!(everything(&repo), was);
    };
    refused(
        "'feat/b' was restacked onto 'feat/a' after this and still sits on it. Undo that \
         restack first.",
    );
    // With work since, that one cannot be undone either, so it is not named as a way out.
    let restacked = repo.tip("feat/b");
    repo.commit("feat/b", "since.txt", "since\n");
    refused(
        "'feat/b' has new commits since the restack, so the restack of 'feat/a' can no longer \
         be undone here.",
    );

    // In order, both go back.
    repo.git(&["update-ref", "refs/heads/feat/b", &restacked]);
    for id in [upper, lower] {
        let undone = undo(repo.arg(), repo.path(), id, &FREE).unwrap();
        assert!(undone.undone, "{undone:?}");
    }
    assert_eq!(everything(&repo), before);
}

/// A failure that is neither a conflict nor a refusal names the branch as well.
#[cfg(unix)]
#[test]
fn a_replay_that_fails_names_its_branch() {
    use super::super::post_land_restack::tests::wrapped_git;
    let (repo, base) = stacked();
    let before = (repo.tip("feat/a"), repo.tip("feat/b"));
    let shown = plan(repo.path(), "feat/b", "main", &base).unwrap();
    let (_dir, path) = wrapped_git(
        r#"case " $* " in *" replay "*feat/a*) echo "fatal: out of space" >&2; exit 128;; esac"#,
    );
    let failed = crate::engine::git_cli::with_test_git_path(&path, || {
        apply(repo.arg(), repo.path(), &shown, &FREE)
    })
    .unwrap_err();
    for told in ["nothing was changed: 'feat/a': ", "out of space"] {
        assert!(failed.message().contains(told), "{told}: {failed:?}");
    }
    assert_eq!((repo.tip("feat/a"), repo.tip("feat/b")), before);
}

/// The whole stack is planned before the first branch moves. In it: a backup on
/// the same commit, which the question used to list as staying and then moved; a
/// locked child with a branch on it, which used to stop everything; and a parent
/// that got another commit after its child was cut, for which planning failed.
#[test]
fn a_cascade_is_planned_as_a_whole() {
    let repo = Repo::new();
    let recorded = |branch: &str, parent: &str, base: &str| {
        GitWriter::set_stack_parent(repo.path(), branch, parent, Some(base)).unwrap();
    };
    repo.child("feat/a", "main");
    let cut = repo.tip("feat/a");
    repo.child("feat/b", "feat/a");
    recorded("feat/b", "feat/a", &cut);
    repo.cut("feat/b-backup", "feat/b");
    repo.child("feat/c", "feat/b");
    repo.child("kept/x", "feat/a");
    recorded("kept/x", "feat/a", &cut);
    repo.child("feat/on-x", "kept/x");
    repo.git(&["config", "--add", "waylode.lockedBranch", "kept/*"]);
    repo.commit("feat/a", "second.txt", "since b was cut\n");
    recorded("feat/a", "main", &repo.tip("main"));
    repo.commit("main", "later.txt", "later\n");
    let stay = ["feat/b-backup", "kept/x", "feat/on-x"];
    let before = stay.map(|branch| repo.tip(branch));

    let shown = cascade(&repo, "feat/a").unwrap();
    assert_eq!(
        names(&shown),
        [
            ("feat/a", vec!["feat/a"]),
            ("feat/b", vec!["feat/b"]),
            ("feat/c", vec!["feat/c"]),
        ]
    );
    assert_eq!(shown[1].base, cut, "not where feat/a is now");
    let mut left: Vec<(&str, &str)> = shown
        .iter()
        .flat_map(|plan| &plan.left_out)
        .map(|left| (left.branch.as_str(), left.why.as_str()))
        .collect();
    left.sort_unstable();
    left.dedup();
    assert_eq!(
        left,
        [
            ("feat/b-backup", "it only marks the same commit as 'feat/b'"),
            ("feat/on-x", "it sits on 'kept/x', which stays"),
            ("kept/x", "it is locked, or under archive/"),
        ]
    );

    run_shown(&repo, &shown);
    assert_eq!(stay.map(|branch| repo.tip(branch)), before);
    let on_main = |branch: &str| repo.git(&["log", "--format=%s", &format!("main..{branch}")]);
    assert_eq!(on_main("feat/a").lines().count(), 2);
    assert_eq!(on_main("feat/b").lines().count(), 3);
    assert_eq!(on_main("feat/c").lines().count(), 4);
    assert_eq!(repo.git(&["rev-parse", "feat/b^"]), repo.tip("feat/a"));
    assert_eq!(repo.git(&["rev-parse", "feat/c^"]), repo.tip("feat/b"));
}

/// The branch asked for is on one commit with a backup. Only the backup's name
/// comes first in the alphabet, so the stack shows the branch as sitting on it.
#[test]
fn restacking_a_branch_leaves_its_backup_whatever_that_is_called() {
    for backup in ["feat/b-backup", "a-backup"] {
        let repo = Repo::new();
        repo.child("feat/b", "main");
        repo.cut(backup, "feat/b");
        repo.child("feat/c", "feat/b");
        repo.commit("main", "later.txt", "later\n");
        let kept = repo.tip(backup);
        let shown = cascade(&repo, "feat/b").unwrap();
        let moving = names(&shown);
        assert!(
            !moving.iter().any(|(_, moves)| moves.contains(&backup)),
            "{moving:?}"
        );
        assert_eq!(shown[0].left_out[0].branch, backup, "{shown:?}");
        run_shown(&repo, &shown);
        assert_eq!(repo.tip(backup), kept);
        assert_ne!(repo.tip("feat/b"), kept);
    }
}

/// The same one step up, where a locked branch marks the commit as well. The stack
/// has `feat/c` on whichever name comes first, and it must not be forgotten. A
/// person sees the plan first, so here the likelier name is enough.
#[test]
fn what_sits_on_a_marked_branch_follows_the_branch() {
    for recorded in [true, false] {
        let repo = Repo::new();
        repo.child("feat/a", "main");
        let cut = repo.tip("feat/a");
        repo.child("feat/b", "feat/a");
        if recorded {
            GitWriter::set_stack_parent(repo.path(), "feat/b", "feat/a", Some(&cut)).unwrap();
        }
        let marks = ["a-backup", "archive/b"];
        for mark in marks {
            repo.cut(mark, "feat/b");
        }
        repo.child("feat/c", "feat/b");
        repo.commit("main", "later.txt", "later\n");
        let kept = marks.map(|mark| repo.tip(mark));
        let shown = cascade(&repo, "feat/a").unwrap();
        assert_eq!(
            names(&shown),
            [
                ("feat/a", vec!["feat/a"]),
                ("feat/b", vec!["feat/b"]),
                ("feat/c", vec!["feat/c"]),
            ]
        );
        for mark in marks {
            let stays = shown.iter().flat_map(|plan| &plan.left_out);
            assert!(stays.into_iter().any(|left| left.branch == mark), "{mark}");
        }
        run_shown(&repo, &shown);
        assert_eq!(marks.map(|mark| repo.tip(mark)), kept);
        assert_eq!(repo.git(&["rev-parse", "feat/c^"]), repo.tip("feat/b"));
    }
}

/// An unrecorded branch inside moves once, with the one that contains it.
#[test]
fn a_branch_inside_another_is_moved_once() {
    let repo = Repo::new();
    repo.child("feat/a", "main");
    let cut = repo.tip("feat/a");
    repo.child("feat/inner", "feat/a");
    repo.child("feat/b", "feat/inner");
    GitWriter::set_stack_parent(repo.path(), "feat/b", "feat/a", Some(&cut)).unwrap();
    repo.commit("main", "later.txt", "later\n");
    let shown = cascade(&repo, "feat/a").unwrap();
    assert_eq!(
        names(&shown),
        [
            ("feat/a", vec!["feat/a"]),
            ("feat/b", vec!["feat/inner", "feat/b"]),
        ]
    );
    run_shown(&repo, &shown);
    assert!(is_ancestor(repo.path(), "feat/inner", "feat/b").unwrap());
    assert!(is_ancestor(repo.path(), "main", "feat/inner").unwrap());
}

/// These were cases of `GitWriter::restack` in `tests/git_ops.rs` and
/// `tests/repo_operation_integration.rs`. The function is gone; what they ask
/// for is not.
mod in_the_persons_checkout {
    use super::*;

    /// As the button does it: the fork point is worked out, not given.
    fn restack(repo: &Repo, branch: &str, onto: &str) -> Result<StackRestack, CommandError> {
        let upstream = GitWriter::prepare_restack(repo.path(), branch, onto, None)?;
        let plan = plan(repo.path(), branch, onto, &upstream)?;
        apply(repo.arg(), repo.path(), &plan, &FREE)
    }

    fn head(repo: &Repo) -> String {
        repo.git(&["branch", "--show-current"])
    }

    #[test]
    fn a_rewritten_parent_brings_no_stale_commit_along() {
        let repo = Repo::new();
        repo.child("feat/a", "main");
        std::fs::write(repo.path().join("base.txt"), "rewritten\n").unwrap();
        repo.git(&[
            "commit",
            "-q",
            "-a",
            "--amend",
            "-m",
            "the parent, rewritten",
        ]);
        restack(&repo, "feat/a", "main").unwrap();
        assert_eq!(
            repo.git(&["log", "--format=%s", "main..feat/a"]),
            "feat/a: feat-a.txt"
        );
        assert_eq!(repo.git(&["rev-parse", "feat/a^"]), repo.tip("main"));
    }

    #[test]
    fn uncommitted_work_stops_it_only_where_the_new_base_has_the_same_file() {
        let repo = Repo::new();
        repo.child("feat/a", "main");
        repo.commit("main", "later.txt", "of main\n");
        repo.git(&["checkout", "-q", "feat/a"]);
        let tip = repo.tip("feat/a");
        let in_the_way = repo.path().join("later.txt");
        std::fs::write(&in_the_way, "uncommitted\n").unwrap();
        let refused = restack(&repo, "feat/a", "main").unwrap_err();
        assert!(refused.message().contains("uncommitted"), "{refused:?}");
        assert_eq!(repo.tip("feat/a"), tip);
        assert_eq!(
            std::fs::read_to_string(&in_the_way).unwrap(),
            "uncommitted\n"
        );

        std::fs::remove_file(&in_the_way).unwrap();
        let apart = repo.path().join("notes.txt");
        std::fs::write(&apart, "keep me\n").unwrap();
        restack(&repo, "feat/a", "main").unwrap();
        assert_eq!(repo.git(&["rev-parse", "feat/a^"]), repo.tip("main"));
        assert_eq!(std::fs::read_to_string(&apart).unwrap(), "keep me\n");
        assert_eq!(std::fs::read_to_string(&in_the_way).unwrap(), "of main\n");
    }

    /// Staged and changed files that Git tracks. Apart from what the new base brings
    /// they stay exactly as they are; in the same place they stop the restack.
    #[test]
    fn staged_and_changed_files_are_kept_or_stop_it() {
        for stage in [false, true] {
            let repo = Repo::new();
            for file in ["mine.txt", "shared.txt"] {
                repo.commit("main", file, "first\n");
            }
            repo.child("feat/a", "main");
            repo.commit("main", "shared.txt", "of main\n");
            repo.git(&["checkout", "-q", "feat/a"]);
            let tip = repo.tip("feat/a");
            let work = |file: &str| {
                std::fs::write(repo.path().join(file), "my work\n").unwrap();
                if stage {
                    repo.git(&["add", file]);
                }
            };
            let seen = || {
                (
                    repo.git(&["status", "--porcelain"]),
                    repo.git(&["diff", "HEAD"]),
                    repo.git(&["diff", "--cached"]),
                )
            };

            work("shared.txt");
            let before = seen();
            let refused = restack(&repo, "feat/a", "main").unwrap_err();
            assert!(refused.message().contains("shared.txt"), "{refused:?}");
            assert_eq!(
                (repo.tip("feat/a"), seen()),
                (tip, before),
                "staged: {stage}"
            );

            repo.git(&["checkout", "-q", "HEAD", "--", "shared.txt"]);
            work("mine.txt");
            let before = seen();
            restack(&repo, "feat/a", "main").unwrap();
            assert_eq!(repo.git(&["rev-parse", "feat/a^"]), repo.tip("main"));
            assert_eq!(seen(), before, "staged: {stage}");
            let shared = std::fs::read_to_string(repo.path().join("shared.txt")).unwrap();
            assert_eq!(shared, "of main\n");
        }
    }

    /// The default branch can have any name. This one is on no list of names.
    #[test]
    fn the_default_branch_is_not_restacked_whatever_it_is_called() {
        let repo = Repo::new();
        let base = repo.tip("main");
        repo.child("line", "main");
        repo.commit("main", "later.txt", "later\n");
        assert!(plan(repo.path(), "line", "main", &base).is_ok());
        repo.child("on-top", "line");
        repo.git(&["update-ref", "refs/remotes/origin/line", &base]);
        repo.git(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/line",
        ]);
        let refused = plan(repo.path(), "line", "main", &base).unwrap_err();
        assert!(
            refused.message().contains("the default branch"),
            "{refused:?}"
        );
        // Below another one it stays, and is named.
        let above = plan(repo.path(), "on-top", "main", &base).unwrap();
        assert_eq!(left_out(&above.left_out), ["line"]);
        assert!(above.left_out[0].why.contains("the default branch"));
    }

    /// The message was "rolled back" when a rebase had started and was aborted.
    /// Now a conflict is found before anything changes, and it says so.
    #[test]
    fn neither_a_conflict_nor_a_success_leaves_another_branch_checked_out() {
        let repo = Repo::new();
        repo.child("feat/a", "main");
        repo.commit("feat/a", "base.txt", "theirs\n");
        repo.commit("main", "base.txt", "ours\n");
        let tip = repo.tip("feat/a");
        let refused = restack(&repo, "feat/a", "main").unwrap_err();
        for told in ["conflict", "nothing was changed"] {
            assert!(refused.message().contains(told), "{refused:?}");
        }
        assert_eq!((repo.tip("feat/a"), head(&repo).as_str()), (tip, "main"));
        assert!(!repo.path().join(".git/rebase-merge").exists());

        repo.child("feat/b", "feat/parent");
        restack(&repo, "feat/b", "main").unwrap();
        assert_eq!(head(&repo), "main");
        assert!(is_ancestor(repo.path(), "main", "feat/b").unwrap());
    }

    #[test]
    fn an_operation_under_way_is_named_and_left_as_it_is() {
        for (args, named) in [
            (["rebase", "feat/a"], "rebase"),
            (["cherry-pick", "feat/a"], "cherry-pick"),
        ] {
            let repo = Repo::new();
            repo.child("feat/a", "main");
            repo.commit("feat/a", "base.txt", "theirs\n");
            repo.commit("main", "base.txt", "ours\n");
            git_text(repo.path(), &args).expect_err("it conflicts");
            let before = repo.git(&["status", "--porcelain"]);
            let refused = restack(&repo, "feat/a", "main").unwrap_err();
            for told in ["already in progress", named] {
                assert!(refused.message().contains(told), "{refused:?}");
            }
            assert!(crate::engine::repo_op::detect(repo.path())
                .unwrap()
                .is_some());
            assert_eq!(repo.git(&["status", "--porcelain"]), before);
        }
    }

    /// Where a branch is checked out decides what may happen to it. A list of the
    /// checkouts that cannot be read is not one without any.
    #[test]
    fn a_failed_read_of_the_checkouts_refuses_and_moves_nothing() {
        let repo = Repo::new();
        let base = repo.tip("main");
        repo.child("feat/a", "main");
        repo.commit("main", "later.txt", "later\n");
        for checked_out in ["main", "feat/a"] {
            repo.git(&["checkout", "-q", checked_out]);
            let before = repo.git(&["for-each-ref", "refs/heads"]);
            let shown = plan(repo.path(), "feat/a", "main", &base).unwrap();
            let refused = crate::engine::process::with_forced_spawn_failure_of("worktree", || {
                apply(repo.arg(), repo.path(), &shown, &FREE)
            });
            assert!(refused.is_err(), "{checked_out}: {refused:?}");
            assert_eq!(repo.git(&["for-each-ref", "refs/heads"]), before);
            assert_eq!(head(&repo), checked_out);
            assert_eq!(repo.git(&["status", "--porcelain"]), "");
        }
    }

    /// The parent was moved and then amended, and no reflog says where the child
    /// was cut. Only the recorded tip still does.
    #[test]
    fn a_child_follows_a_revised_parent_from_the_recorded_tip_only() {
        let repo = Repo::new();
        repo.child("a", "main");
        repo.child("b", "a");
        let recorded = repo.tip("a");
        repo.commit("main", "later.txt", "later\n");
        restack(&repo, "a", "main").unwrap();
        repo.git(&["checkout", "-q", "a"]);
        std::fs::write(repo.path().join("a.txt"), "revised\n").unwrap();
        repo.git(&["commit", "-q", "-a", "--amend", "-m", "a: revised"]);
        repo.git(&["checkout", "-q", "main"]);
        repo.git(&[
            "reflog",
            "expire",
            "--expire=now",
            "--expire-unreachable=now",
            "--all",
        ]);
        let collapsed = GitWriter::prepare_restack(repo.path(), "b", "a", None).unwrap();
        assert_ne!(collapsed, recorded);
        let refused = restack(&repo, "b", "a").unwrap_err();
        assert!(
            refused.message().contains("nothing was changed"),
            "{refused:?}"
        );

        let upstream = GitWriter::prepare_restack(repo.path(), "b", "a", Some(&recorded)).unwrap();
        assert_eq!(upstream, recorded);
        let plan = plan(repo.path(), "b", "a", &upstream).unwrap();
        assert!(plan.warnings[0].contains("a: a.txt"), "{:?}", plan.warnings);
        apply(repo.arg(), repo.path(), &plan, &FREE).unwrap();
        assert_eq!(repo.git(&["log", "--format=%s", "a..b"]), "b: b.txt");
        assert_eq!(repo.git(&["rev-parse", "b^"]), repo.tip("a"));
        assert_eq!(repo.git(&["rev-parse", "a^"]), repo.tip("main"));
    }
}

/// What an agent gets from the MCP tool.
mod mcp {
    use super::*;

    fn propose(repo: &Repo, base: &str) -> Result<serde_json::Value, String> {
        crate::mcp::handle_tool_call(
            "waylode_stack_restack",
            &serde_json::json!({
                "repo_path": repo.arg(), "branch": "feat/b", "onto": "main", "fork_point": base,
            }),
        )
    }

    /// No branch, checkout, undo snapshot or stack record changes.
    #[test]
    fn an_agent_gets_a_proposal_and_nothing_changes() {
        let (repo, base) = stacked();
        repo.git(&["checkout", "-q", "feat/b"]);
        let state = || {
            let stacks = std::fs::read(repo.path().join(".git/gitpulse/stacks.json")).ok();
            (
                repo.git(&["for-each-ref"]),
                repo.git(&["rev-parse", "--symbolic-full-name", "HEAD"]),
                repo.git(&["status", "--porcelain"]),
                stacks,
            )
        };
        let before = state();
        let answer = propose(&repo, &base).unwrap();
        assert_eq!(state(), before);
        assert_eq!(answer["changed"], false, "{answer}");
        assert_eq!(answer["warnings"], serde_json::json!([]), "{answer}");
        let names = |key: &str| -> Vec<String> {
            let listed = answer[key].as_array().expect(key);
            let name = |b: &serde_json::Value| b["branch"].as_str().unwrap().to_string();
            listed.iter().map(name).collect()
        };
        assert_eq!(names("would_move"), ["feat/a", "feat/b"]);
        assert_eq!(
            names("left_out"),
            ["archive/a-old", "kept/a", "feat/b-backup"]
        );
        let told = answer["output"].as_str().unwrap();
        assert!(
            told.contains("Nothing was changed") && told.contains("feat/a, feat/b"),
            "{told}"
        );
        let line = answer["proposal"].as_str().unwrap();
        assert_eq!(line, format!("feat/b onto main after {base}"));
        for told_to_do in ["Restack onto…", line] {
            assert!(told.contains(told_to_do), "{told}");
        }
    }

    /// The dialog takes everything above along, so the proposal names it.
    #[test]
    fn a_proposal_names_what_sits_above() {
        let (repo, base) = stacked();
        let answer = crate::mcp::handle_tool_call(
            "waylode_stack_restack",
            &serde_json::json!({
                "repo_path": repo.arg(), "branch": "feat/a", "onto": "main", "fork_point": base,
            }),
        )
        .unwrap();
        let shown = cascade(&repo, "feat/a").unwrap();
        let moves: Vec<_> = shown.iter().flat_map(|plan| &plan.moves).collect();
        assert_eq!(moves.len(), 2, "{moves:?}");
        assert_eq!(answer["would_move"], serde_json::json!(moves), "{answer}");
        let told = answer["output"].as_str().unwrap();
        assert!(told.contains("feat/a, feat/b"), "{told}");
    }

    /// A command that a person may choose to run is not handed to an agent.
    #[test]
    fn a_refusal_hands_an_agent_no_command() {
        let (repo, base) = stacked();
        repo.git(&[
            "update-ref",
            "refs/remotes/origin/feat/a",
            &repo.tip("feat/a"),
        ]);
        repo.git(&["config", "remote.origin.url", "somewhere"]);
        const ALL: &str = "+refs/heads/*:refs/remotes/origin/*";
        repo.git(&["config", "remote.origin.fetch", ALL]);
        let pushed = propose(&repo, &base).unwrap_err();
        repo.git(&["update-ref", "-d", "refs/remotes/origin/feat/a"]);
        repo.git(&["config", "--unset", "remote.origin.fetch"]);
        let unclear = propose(&repo, &base).unwrap_err();
        repo.git(&["config", "--remove-section", "remote.origin"]);
        let at = repo.worktree("feat/a");
        git_text(
            &at,
            &["merge", "-q", "--no-ff", "-m", "merge", "feat/parent"],
        )
        .unwrap();
        repo.git(&["branch", "-f", "feat/b", "feat/a"]);
        repo.commit("feat/b", "b.txt", "b\n");
        let merge = propose(&repo, &base).unwrap_err();
        for (refused, why) in [
            (pushed, "already pushed"),
            (unclear, "cannot be told"),
            (merge, "merge commit"),
        ] {
            assert!(refused.contains(why), "{refused}");
            assert!(
                refused.contains("A person decides this in Waylode"),
                "{refused}"
            );
            for command in ["git rebase", "git push", "git config", "By hand"] {
                assert!(!refused.contains(command), "{command}: {refused}");
            }
        }
    }

    /// `auto` is the person's word about their own landings. An agent that lands a
    /// branch, with either tool, moves nothing that sits on it, records no restack, and
    /// gets a proposal when it asks.
    #[test]
    fn a_landing_by_an_agent_moves_nothing_with_automatic_on() {
        use crate::engine::land_queue::PostLandRestackMode;
        // This one is lent to the queue's worker, which asks the gate while this waits.
        let serial = crate::harness::sidecar::test_serial();
        let config = tempfile::tempdir().unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .remove(crate::tool_config::TOOL_CONFIG_ENV)
            .remove(crate::tool_config::LEGACY_TOOL_CONFIG_ENV)
            .set(crate::path_layout::WAYLODE_CONFIG_DIR_ENV, config.path())
            .invalidating(crate::tool_config::invalidate_cache);
        let own = crate::tool_config::config_path().unwrap();
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(
            own,
            r#"{"version":1,"land_queue":{"post_land_restack":"auto"}}"#,
        )
        .unwrap();
        crate::tool_config::invalidate_cache();

        for tool in ["waylode_worktree_merge_batch", "waylode_worktree_merge"] {
            let repo = Repo::new();
            repo.child("feat/child", "feat/parent");
            repo.commit("main", "later.txt", "later\n");
            let mode = crate::engine::land_queue::global_land_queue()
                .resolve_post_land_restack_mode(repo.path());
            assert_eq!(mode, PostLandRestackMode::Auto, "the app would restack");
            let (child, main) = (repo.tip("feat/child"), repo.tip("main"));
            let cut = repo.tip("feat/parent");
            let lane = serde_json::json!({
                "branch": "feat/parent", "squash": true,
            });
            let mut asked = serde_json::json!({"repo_path": repo.arg(), "target_branch": "main"});
            if tool.ends_with("batch") {
                asked["lanes"] = serde_json::json!([lane]);
            } else {
                asked["source_branch"] = "feat/parent".into();
                asked["squash"] = true.into();
            }
            let answer = crate::mcp::handle_tool_call(tool, &asked).unwrap();
            assert_ne!(repo.tip("main"), main, "{tool} landed nothing: {answer}");
            assert_eq!(repo.tip("feat/child"), child, "{tool}");
            let records = super::super::super::post_land_restack::records(repo.path()).unwrap();
            assert!(records.is_empty(), "{tool}: {records:?}");
            if tool.ends_with("batch") {
                assert_eq!(answer["post_land_restack_mode"], "suggest", "{answer}");
                assert_eq!(answer["restack_id"], serde_json::Value::Null, "{answer}");
                let step = &answer["restack_steps"][0];
                assert_eq!(step["branch"], "feat/child", "{answer}");
                assert_eq!(step["status"], "suggested", "{answer}");
            }

            let proposal = crate::mcp::handle_tool_call(
                "waylode_stack_restack",
                &serde_json::json!({
                    "repo_path": repo.arg(), "branch": "feat/child", "onto": "main",
                    "fork_point": cut,
                }),
            )
            .unwrap();
            assert_eq!(
                proposal["would_move"][0]["branch"], "feat/child",
                "{proposal}"
            );
            assert_eq!(repo.tip("feat/child"), child, "{tool}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_git_that_is_too_old_is_named_in_the_answer() {
        let (repo, base) = stacked();
        let script = r#"case " $* " in *" replay "*) exit 1;; esac"#;
        let (_dir, path) = super::super::super::post_land_restack::tests::wrapped_git(script);
        let refused = crate::engine::git_cli::with_test_git_path(&path, || {
            propose(&repo, &base).unwrap_err()
        });
        assert!(refused.contains("came with Git 2.53"), "{refused}");
    }

    /// What the button refuses is refused here, for the same reason.
    #[test]
    fn a_restack_that_would_be_refused_says_why() {
        let (repo, base) = stacked();
        repo.git(&["config", "--add", "waylode.lockedBranch", "feat/b"]);
        let refused = propose(&repo, &base).unwrap_err();
        assert!(
            refused.contains("'feat/b' was not restacked: it is locked"),
            "{refused}"
        );
    }
}

/// `feat/x` and `feat/y` on it, where `feat/x` conflicts with what main has got
/// since: over imports both have added, or over the same line.
fn conflicting(same_line: bool) -> (Repo, String) {
    let source = |import: &str, says: &str| {
        format!("use std::fmt;\n{import}\nfn main() {{\n    println!(\"{says}\");\n}}\n")
    };
    let repo = Repo::new();
    let base = repo.commit("main", "src.rs", &source("", "hello"));
    repo.cut("feat/x", "main");
    let (ours, theirs) = if same_line {
        (source("", "main"), source("", "feat"))
    } else {
        (
            source("use std::fs;\n", "hello"),
            source("use std::io;\n", "hello"),
        )
    };
    repo.commit("feat/x", "src.rs", &theirs);
    repo.child("feat/y", "feat/x");
    repo.commit("main", "src.rs", &ours);
    (repo, base)
}

const BY_RULE: Checks<'static> = Checks {
    auto_resolve: true,
    ..FREE
};

#[test]
fn a_conflict_stops_the_restack_until_the_person_lets_rules_settle_it() {
    let (repo, base) = conflicting(false);
    let before = (repo.tip("feat/x"), repo.tip("feat/y"));
    let plan = plan(repo.path(), "feat/y", "main", &base).unwrap();
    let refused = apply(repo.arg(), repo.path(), &plan, &FREE).unwrap_err();
    assert!(refused.message().contains("conflict with"), "{refused:?}");
    assert!(!refused.message().contains("by rule"), "{refused:?}");
    assert_eq!((repo.tip("feat/x"), repo.tip("feat/y")), before);

    let done = apply(repo.arg(), repo.path(), &plan, &BY_RULE).unwrap();
    assert_eq!(done.moved.len(), 2);
    assert_eq!(repo.git(&["rev-parse", "feat/x^"]), repo.tip("main"));
    assert_eq!(repo.git(&["rev-parse", "feat/y^"]), repo.tip("feat/x"));
    let settled = repo.git(&["show", "feat/y:src.rs"]);
    for line in ["use std::fmt;", "use std::fs;", "use std::io;"] {
        assert_eq!(settled.matches(line).count(), 1, "{settled}");
    }
    assert!(!settled.contains("<<<<<<<"), "{settled}");
    let files = |at: usize| -> Vec<&str> {
        let settled = done.moved[at].settled.iter();
        settled.map(|file| file.path.as_str()).collect()
    };
    assert_eq!((files(0), files(1)), (vec!["src.rs"], vec![]));
    let note = done.note.as_deref().unwrap();
    assert!(
        note.contains("'feat/x': ") && note.contains("src.rs (added imports)"),
        "{note}"
    );
    assert!(!note.contains("'feat/y'"), "{note}");
}

#[test]
fn a_conflict_no_rule_settles_moves_no_branch_of_the_stack() {
    let (repo, base) = conflicting(true);
    let before = (repo.tip("feat/x"), repo.tip("feat/y"));
    let plan = plan(repo.path(), "feat/y", "main", &base).unwrap();
    let refused = apply(repo.arg(), repo.path(), &plan, &BY_RULE).unwrap_err();
    let said = refused.message();
    assert!(said.contains("Nothing was settled by rule"), "{said}");
    assert!(said.contains("src.rs"), "{said}");
    assert_eq!((repo.tip("feat/x"), repo.tip("feat/y")), before);
}

/// What the rules settled is said as well when something fails after the branches have
/// moved, by a crash or because the checkout cannot follow and they cannot go back.
#[cfg(unix)]
#[test]
fn branches_left_on_settled_files_still_name_them() {
    use super::super::post_land_restack::{records, tests::wrapped_git};
    let named = "src.rs (added imports)";
    let (repo, base) = conflicting(false);
    let shown = plan(repo.path(), "feat/y", "main", &base).unwrap();
    crate::engine::git_writer::CRASH_AFTER_REFS.set(true);
    let crash = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        apply(repo.arg(), repo.path(), &shown, &BY_RULE)
    }));
    assert!(crash.is_err());
    let found = records(repo.path()).unwrap().remove(0);
    let notes: Vec<&str> = found
        .steps
        .iter()
        .map(|step| step.note.as_deref().unwrap())
        .collect();
    assert!(notes.iter().all(|note| note.contains("may still show")));
    assert!(notes[0].contains(named), "{notes:?}");
    assert!(!notes[1].contains(named), "{notes:?}");

    let (repo, base) = conflicting(false);
    repo.worktree("feat/y");
    let shown = plan(repo.path(), "feat/y", "main", &base).unwrap();
    let (_dir, path) = wrapped_git(
        r#"case " $* " in
*" read-tree "*) exit 128;;
*" update-ref --stdin"*) if [ -e "$here/moved" ]; then exit 1; fi; : > "$here/moved";;
esac"#,
    );
    let told = crate::engine::git_cli::with_test_git_path(&path, || {
        apply(repo.arg(), repo.path(), &shown, &BY_RULE).unwrap_err()
    });
    let told = told.message();
    assert!(told.contains("all the same: feat/x, feat/y."), "{told}");
    assert!(
        told.contains("'feat/x': ") && told.contains(named),
        "{told}"
    );
    let found = records(repo.path()).unwrap().remove(0);
    let note = found.steps[0].note.as_deref().unwrap();
    assert!(
        note.contains(named) && note.contains("rollback was incomplete"),
        "{note}"
    );
}
