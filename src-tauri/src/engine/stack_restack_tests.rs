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
        "git update-index -q --refresh",
        "git read-tree -m -u <oid> <oid>",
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
                gate: &|command| {
                    assert!(command.vouched(), "{command:?}");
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
            assert_eq!(result.unwrap_err().message(), "not allowed here");
            assert_eq!((repo.tip("feat/a"), repo.tip("feat/b")), before);
        }
    }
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
    for (pushed, top, flag) in [
        ("feat/a", "feat/b", " --update-refs"),
        ("feat/b", "feat/b", " --update-refs"),
        ("feat/a", "feat/a", ""),
    ] {
        let (repo, base) = stacked();
        let remote = tempfile::tempdir().unwrap();
        let at = remote.path().to_str().unwrap();
        crate::engine::git_cli::git_global(&["init", "-q", "--bare", at]).unwrap();
        repo.git(&["remote", "add", "origin", at]);
        repo.git(&["push", "-q", "origin", pushed]);
        let refused = plan(repo.path(), top, "main", &base).unwrap_err();
        let command = format!("git rebase{flag} --onto main {} {top}", short(&base));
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

/// The person agreed to what was shown. A branch that joined the range since is
/// not moved along unseen.
#[test]
fn only_what_was_shown_is_moved() {
    let (repo, base) = stacked();
    let shown = plan(repo.path(), "feat/b", "main", &base).unwrap();
    shown.require_agreed(&shown.moves).unwrap();
    repo.commit("feat/b", "more.txt", "more\n");
    repo.cut("feat/new", "feat/b~1");
    let now = plan(repo.path(), "feat/b", "main", &base).unwrap();
    let refused = now.require_agreed(&shown.moves).unwrap_err();
    assert!(
        refused.message().contains("since it was shown"),
        "{refused:?}"
    );
    now.require_agreed(&[]).unwrap_err();
}

/// The question for a stack names what each step moves, before the first one ran:
/// the second branch still sits on its parent then.
#[test]
fn a_cascade_is_planned_as_a_whole() {
    let repo = Repo::new();
    repo.child("feat/a", "main");
    repo.child("feat/b", "feat/a");
    repo.commit("main", "later.txt", "later\n");
    let request = |branch: &str, onto: &str, fork_point: Option<String>| RestackRequest {
        branch: branch.to_string(),
        onto: onto.to_string(),
        fork_point,
    };
    let requests = [
        request("feat/a", "main", None),
        request("feat/b", "feat/a", Some(repo.tip("feat/a"))),
    ];
    let shown = plan_each(repo.path(), &requests).unwrap();
    let names = |plan: &StackRestackPlan| -> Vec<String> {
        plan.moves.iter().map(|step| step.branch.clone()).collect()
    };
    assert_eq!(names(&shown[0]), ["feat/a"]);
    assert_eq!(names(&shown[1]), ["feat/b"]);
    for (request, shown) in requests.iter().zip(&shown) {
        let upstream = GitWriter::prepare_restack(
            repo.path(),
            &request.branch,
            &request.onto,
            request.fork_point.as_deref(),
        )
        .unwrap();
        let plan = plan(repo.path(), &request.branch, &request.onto, &upstream).unwrap();
        plan.require_agreed(&shown.moves).unwrap();
        apply(repo.arg(), repo.path(), &plan, &FREE).unwrap();
    }
    assert_eq!(repo.git(&["rev-parse", "feat/b~2"]), repo.tip("main"));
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
            told.contains("Nothing was changed") && told.contains("Restack button"),
            "{told}"
        );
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
