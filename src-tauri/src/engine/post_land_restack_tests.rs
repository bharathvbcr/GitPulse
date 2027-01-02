// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::procguard::LockedSpawn as _;
use std::cell::RefCell;

type Hook = Box<dyn FnMut(&str)>;

thread_local! {
    static BETWEEN: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

/// Runs what a test put between the check for an agent and the rewrite.
pub(super) fn between_check_and_rewrite(_repo_path: &str, branch: &str) {
    if let Some(mut hook) = BETWEEN.with(|slot| slot.borrow_mut().take()) {
        hook(branch);
        BETWEEN.with(|slot| *slot.borrow_mut() = Some(hook));
    }
}

fn between(hook: impl FnMut(&str) + 'static) {
    BETWEEN.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

/// `main`, and `feat/parent` cut from it at one commit.
pub(in crate::engine) struct Repo {
    pub dir: tempfile::TempDir,
}

impl Repo {
    pub(in crate::engine) fn new() -> Self {
        let dir = crate::test_support::git_repo();
        let repo = Self { dir };
        repo.git(&["config", "user.name", "T"]);
        repo.git(&["config", "user.email", "t@example.com"]);
        repo.git(&["checkout", "-q", "-B", "main"]);
        std::fs::create_dir_all(repo.path().join(".waylode")).unwrap();
        std::fs::write(
            repo.path().join(".waylode/ci.toml"),
            "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
        )
        .unwrap();
        repo.commit("main", "base.txt", "base\n");
        crate::test_support::trust_repo(repo.path());
        repo.cut("feat/parent", "main");
        repo.commit("feat/parent", "parent.txt", "p1\n");
        repo
    }

    pub(in crate::engine) fn path(&self) -> &Path {
        self.dir.path()
    }

    pub(in crate::engine) fn arg(&self) -> &str {
        self.path().to_str().unwrap()
    }

    pub(in crate::engine) fn git(&self, args: &[&str]) -> String {
        git_text(self.path(), args)
            .unwrap_or_else(|e| panic!("git {args:?}: {}", e.message()))
            .trim()
            .to_string()
    }

    pub(in crate::engine) fn cut(&self, branch: &str, from: &str) {
        self.git(&["branch", "-q", branch, from]);
    }

    /// Commits to `branch` wherever it is checked out, or in passing.
    pub(in crate::engine) fn commit(&self, branch: &str, file: &str, content: &str) -> String {
        let held = crate::engine::worktree::read_worktree_entries(self.path())
            .unwrap()
            .into_iter()
            .find(|entry| entry.branch.as_deref() == Some(branch))
            .map(|entry| PathBuf::from(entry.path));
        let passing = tempfile::tempdir().unwrap();
        let at = held.clone().unwrap_or_else(|| passing.path().join("wt"));
        if held.is_none() {
            self.git(&["worktree", "add", "-q", at.to_str().unwrap(), branch]);
        }
        std::fs::write(at.join(file), content).unwrap();
        git_text(&at, &["add", "-A"]).unwrap();
        git_text(&at, &["commit", "-q", "-m", &format!("{branch}: {file}")]).unwrap();
        if held.is_none() {
            self.git(&["worktree", "remove", "--force", at.to_str().unwrap()]);
        }
        self.tip(branch)
    }

    /// Cuts `branch` from `from` with one commit that adds a file of its own.
    pub(in crate::engine) fn child(&self, branch: &str, from: &str) -> String {
        self.cut(branch, from);
        self.commit(branch, &format!("{}.txt", branch.replace('/', "-")), branch)
    }

    pub(in crate::engine) fn worktree(&self, branch: &str) -> PathBuf {
        let at = self.path().join("wts").join(branch.replace('/', "-"));
        std::fs::write(self.path().join(".git/info/exclude"), "wts/\n").unwrap();
        self.git(&["worktree", "add", "-q", at.to_str().unwrap(), branch]);
        at
    }

    pub(in crate::engine) fn tip(&self, branch: &str) -> String {
        branch_tip(self.path(), branch).unwrap()
    }

    /// Every file of `branch` with its content.
    pub(in crate::engine) fn files(&self, branch: &str) -> BTreeMap<String, String> {
        self.git(&["ls-tree", "-r", "--name-only", branch])
            .lines()
            .map(|file| {
                let content = self.git(&["show", &format!("{branch}:{file}")]);
                (file.to_string(), content)
            })
            .collect()
    }

    pub(in crate::engine) fn stack(&self) -> Vec<StackedBranchNode> {
        crate::commands::stack_hierarchy_for_repo(self.arg())
            .unwrap()
            .nodes
    }

    /// Lands `feat/parent` as one squashed commit, the way that makes a plain
    /// `git rebase` of its children conflict with their parent's own commits.
    pub(in crate::engine) fn land_parent(&self) -> Vec<StackedBranchNode> {
        let stack = self.stack();
        self.git(&["merge", "-q", "--squash", "feat/parent"]);
        self.git(&["commit", "-q", "-m", "feat/parent (squashed)"]);
        stack
    }

    pub(in crate::engine) fn after(
        &self,
        mode: PostLandRestackMode,
        checks: &Checks<'_>,
    ) -> AfterLanding {
        let stack = self.land_parent();
        self.after_with(mode, Ok(stack), checks)
    }

    pub(in crate::engine) fn after_with(
        &self,
        mode: PostLandRestackMode,
        stack: Result<Vec<StackedBranchNode>, CommandError>,
        checks: &Checks<'_>,
    ) -> AfterLanding {
        let landed = HashSet::from(["feat/parent".to_string()]);
        after_landing(
            self.arg(),
            self.path(),
            "main",
            mode,
            stack,
            &landed,
            checks,
        )
    }

    pub(in crate::engine) fn plan(&self) -> Vec<Step> {
        let landed = HashSet::from(["feat/parent".to_string()]);
        plan(self.path(), &self.stack(), &landed, "main").unwrap()
    }
}

pub(in crate::engine) const FREE: Checks<'static> = Checks {
    auto_resolve: false,
    gate: &|_| Ok(()),
    worktree_free: &|_| Ok(()),
};

fn status<'a>(after: &'a AfterLanding, branch: &str) -> (RestackStatus, &'a str) {
    let step = after
        .steps
        .iter()
        .find(|step| step.branch == branch)
        .unwrap_or_else(|| panic!("{branch} is not in {:?}", after.steps));
    (step.status, step.note.as_deref().unwrap_or(""))
}

/// The child was cut at p1; then the parent got p2, which the child never had.
#[test]
fn the_fork_point_is_where_the_child_was_cut_not_the_parents_tip() {
    let repo = Repo::new();
    let p1 = repo.tip("feat/parent");
    repo.child("feat/child", "feat/parent");
    GitWriter::set_stack_parent(repo.path(), "feat/child", "feat/parent", Some(&p1)).unwrap();
    let p2 = repo.commit("feat/parent", "parent.txt", "p2\n");
    let steps = repo.plan();
    assert_eq!(steps[0].fork_point, p1, "not {p2}");

    // The parent is recorded without the commit: git finds the same one.
    GitWriter::set_stack_parent(repo.path(), "feat/child", "feat/parent", None).unwrap();
    assert_eq!(repo.plan()[0].fork_point, p1);

    // And the restack applies the child's commit alone, without a conflict.
    let after = repo.after(PostLandRestackMode::Auto, &FREE);
    assert_eq!(status(&after, "feat/child").0, RestackStatus::Restacked);
    assert_eq!(repo.git(&["rev-list", "--count", "main..feat/child"]), "1");
    assert_eq!(repo.files("feat/child")["parent.txt"], "p2");
}

/// The parent was amended, or reset to before what the child was built on. Both
/// look the same, and both would drop a commit that is in the child alone. This
/// used to be rewritten from the recorded base without a word.
#[test]
fn a_commit_that_only_the_child_still_has_is_named_and_never_dropped() {
    type Change = fn(&Repo);
    let changes: [Change; 2] = [
        |repo| {
            repo.git(&["checkout", "-q", "feat/parent"]);
            repo.git(&["commit", "-q", "--amend", "-m", "said better"]);
            repo.git(&["checkout", "-q", "main"]);
        },
        |repo| {
            repo.git(&["update-ref", "refs/heads/feat/parent", "feat/parent~1"]);
        },
    ];
    for change in changes {
        let repo = Repo::new();
        let a2 = repo.commit("feat/parent", "handed-over.txt", "work of a2\n");
        repo.child("feat/child", "feat/parent");
        repo.child("feat/grandchild", "feat/child");
        GitWriter::set_stack_parent(repo.path(), "feat/child", "feat/parent", Some(&a2)).unwrap();
        change(&repo);
        let tips = [repo.tip("feat/child"), repo.tip("feat/grandchild")];

        let after = repo.after(PostLandRestackMode::Auto, &FREE);
        let (got, note) = status(&after, "feat/child");
        assert_eq!(got, RestackStatus::Suggested, "{note}");
        assert!(note.contains("feat/parent: handed-over.txt"), "{note}");
        assert_eq!(status(&after, "feat/grandchild").0, RestackStatus::Skipped);
        assert_eq!([repo.tip("feat/child"), repo.tip("feat/grandchild")], tips);

        // By hand it is named as well, before anything moves.
        let plan = crate::engine::stack_restack::plan(repo.path(), "feat/child", "main", &a2);
        let warned = plan.unwrap().warnings.join(" ");
        assert!(warned.contains("feat/parent: handed-over.txt"), "{warned}");
    }
}

#[test]
fn the_recorded_base_yields_to_what_the_child_has_taken_in_since() {
    let repo = Repo::new();
    let p1 = repo.tip("feat/parent");
    repo.child("feat/child", "feat/parent");
    let base = repo.tip("main");
    let node = |branch: &str| StackedBranchNode {
        branch_name: branch.to_string(),
        tip_commit_id: repo.tip(branch),
        parent_branch_name: None,
        child_branch_names: Vec::new(),
        commit_count_ahead_of_parent: 0,
    };
    let found = |recorded: &str| {
        let (parent, child) = (node("feat/parent"), node("feat/child"));
        fork_point(repo.path(), &parent, &child, Some(recorded), "main").unwrap()
    };
    // The recorded base is older than what the child has taken in since.
    assert_eq!(found(&base), (p1.clone(), None));
    // The recorded commit is not in the child: git's answer.
    let other = repo.child("feat/other", "main");
    assert_eq!(found(&other), (p1, None));
}

#[test]
fn branches_that_are_not_children_are_left_out() {
    let repo = Repo::new();
    repo.cut("feat/parent-backup", "feat/parent");
    repo.child("feat/child", "feat/parent");
    repo.child("archive/old", "feat/parent");
    repo.child("kept/topic", "feat/parent");
    repo.child("develop", "feat/parent");
    repo.git(&["config", "--add", "waylode.lockedBranch", "kept/*"]);
    let planned = repo.plan();
    let movable: Vec<&str> = planned
        .iter()
        .filter(|step| step.held.is_none())
        .map(|step| step.branch.as_str())
        .collect();
    assert_eq!(movable, ["feat/child"]);
    assert!(planned.iter().all(|step| step.onto == "main"));
    // It is named, so that a person knows it stays, and a new branch there can move.
    let backup = planned
        .iter()
        .find(|step| step.branch == "feat/parent-backup");
    let (status, why) = backup.unwrap().held.as_ref().unwrap();
    assert_eq!(*status, RestackStatus::Suggested, "{why}");
}

/// They used to be missing from the answer, as if they were not stacked at all.
/// Where they were cut is recorded, before the landed branch goes: one can be
/// unlocked later.
#[test]
fn protected_locked_and_archived_children_are_shown_with_the_reason() {
    let kept = [
        ("archive/old", "under archive/"),
        ("develop", "a protected branch"),
        ("kept/topic", "locked"),
    ];
    for mode in [PostLandRestackMode::Suggest, PostLandRestackMode::Auto] {
        let repo = Repo::new();
        for (branch, _) in kept {
            repo.child(branch, "feat/parent");
        }
        repo.git(&["config", "--add", "waylode.lockedBranch", "kept/*"]);
        let tips = kept.map(|(branch, _)| repo.tip(branch));
        let cut = repo.tip("feat/parent");
        let after = repo.after(mode, &FREE);
        for (branch, why) in kept {
            let (got, note) = status(&after, branch);
            assert_eq!(got, RestackStatus::Kept, "{mode:?} {branch}: {note}");
            assert!(note.contains(why), "{mode:?} {branch}: {note}");
        }
        assert_eq!(kept.map(|(branch, _)| repo.tip(branch)), tips, "{mode:?}");
        let recorded = GitWriter::read_stack_metadata(repo.path()).unwrap();
        for (branch, _) in kept {
            let base = recorded[branch].base_oid.as_deref();
            assert_eq!(base, Some(cut.as_str()), "{mode:?} {branch}");
        }
        assert!(after.keep_landed.is_none(), "{mode:?}: {after:?}");
    }
}

/// `feat/b` on the landed branch, `backup` on the same commit, `feat/c` on top.
fn with_backup(backup: &str, recorded: bool) -> Repo {
    let repo = Repo::new();
    for locked in ["*-locked", "feat/*-locked"] {
        repo.git(&["config", "--add", "waylode.lockedBranch", locked]);
    }
    repo.child("feat/b", "feat/parent");
    repo.cut(backup, "feat/b");
    repo.child("feat/c", "feat/b");
    if recorded {
        let cut = repo.tip("feat/parent");
        GitWriter::set_stack_parent(repo.path(), "feat/b", "feat/parent", Some(&cut)).unwrap();
    }
    repo
}

const BACKUPS: [&str; 5] = [
    "a-backup",
    "feat/b-backup",
    "a-locked",
    "feat/b-locked",
    "archive/b",
];

/// The stack hangs one of two branches on the same commit under the other, by
/// name. With a backup that comes first, the backup used to be restacked and the
/// branch stayed behind without a word. Now a record decides. Without one it would
/// be a guess, and nothing moves on that.
#[test]
fn a_backup_is_never_taken_for_the_branch() {
    for mode in [PostLandRestackMode::Suggest, PostLandRestackMode::Auto] {
        for backup in BACKUPS {
            for recorded in [true, false] {
                let case = format!("{mode:?}, {backup}, recorded: {recorded}");
                let repo = with_backup(backup, recorded);
                let cut = repo.tip("feat/parent");
                let tips = ["feat/b", backup, "feat/c"].map(|branch| repo.tip(branch));
                let after = repo.after(mode, &FREE);
                assert!(after.keep_landed.is_none(), "{case}: {after:?}");

                let moves = recorded && mode == PostLandRestackMode::Auto;
                let (branch, why) = status(&after, "feat/b");
                let (above, _) = status(&after, "feat/c");
                if moves {
                    assert_eq!(branch, RestackStatus::Restacked, "{case}: {why}");
                    assert_eq!(above, RestackStatus::Restacked, "{case}");
                    assert_eq!(repo.git(&["rev-parse", "feat/b^"]), repo.tip("main"));
                    assert_eq!(repo.git(&["rev-parse", "feat/c^"]), repo.tip("feat/b"));
                } else {
                    assert_eq!(branch, RestackStatus::Suggested, "{case}: {why}");
                    assert_ne!(above, RestackStatus::Restacked, "{case}");
                    let unclear = why.contains(&format!("feat/b, {backup}"));
                    assert_eq!(unclear, !recorded, "{case}: {why}");
                    let now = ["feat/b", backup, "feat/c"].map(|branch| repo.tip(branch));
                    assert_eq!(now, tips, "{case}");
                }

                assert_eq!(repo.tip(backup), tips[1], "{case}");
                let (stays, why) = status(&after, backup);
                let locked = backup.contains("locked") || backup.contains("archive/");
                if locked || recorded {
                    assert_eq!(stays, RestackStatus::Kept, "{case}: {why}");
                    let reason = if locked {
                        "locked"
                    } else {
                        "commit as 'feat/b'"
                    };
                    assert!(why.contains(reason), "{case}: {why}");
                } else {
                    assert_eq!(stays, RestackStatus::Suggested, "{case}: {why}");
                    assert!(why.contains("Nothing recorded"), "{case}: {why}");
                }
                // The likelier one comes first where a person looks.
                let place = |name: &str| after.steps.iter().position(|s| s.branch == name);
                assert!(place("feat/b") < place(backup), "{case}: {after:?}");

                let saved = GitWriter::read_stack_metadata(repo.path()).unwrap();
                assert_eq!(saved[backup].base_oid.as_ref(), Some(&cut), "{case}");
                if !moves {
                    assert_eq!(saved["feat/b"].base_oid.as_ref(), Some(&cut), "{case}");
                    assert_eq!(saved["feat/c"].base_oid.as_ref(), Some(&tips[0]), "{case}");
                }
            }
        }
    }
}

/// Saving where each branch was cut puts all of them on record. That must not look
/// like the stack's own record at the next landing, nor after a rename.
#[test]
fn a_saved_fork_point_does_not_say_which_branch_is_the_real_one() {
    for recorded in [true, false] {
        let repo = with_backup("bak", recorded);
        repo.after(PostLandRestackMode::Suggest, &FREE);
        GitWriter::rename_branch(repo.arg(), "bak", "b").unwrap();
        let saved = GitWriter::read_stack_metadata(repo.path()).unwrap();
        assert_eq!(saved.len(), 3, "{saved:?}");
        let mut names = ["b", "feat/b"];
        let known = crate::engine::stack_restack::branch_first(&mut names, &["main"], &saved);
        assert_eq!(known, recorded);
        assert_eq!(names[0], if recorded { "feat/b" } else { "b" });
    }
}

/// What a record says ends with the branch it names. A backup recorded on a branch
/// that was renamed in a terminal since used to count as the branch. So did one that
/// was recorded elsewhere and then moved onto this commit.
#[test]
fn a_record_that_names_nothing_below_does_not_decide() {
    let renamed = with_backup("bak", false);
    let tip = renamed.tip("feat/b");
    GitWriter::set_stack_parent(renamed.path(), "bak", "feat/b", Some(&tip)).unwrap();
    renamed.git(&["branch", "-m", "feat/b", "feat/b-v2"]);

    let moved_here = Repo::new();
    moved_here.child("feat/b", "feat/parent");
    moved_here.cut("feat/x", "main");
    let main = moved_here.tip("main");
    GitWriter::set_stack_parent(moved_here.path(), "feat/x", "main", Some(&main)).unwrap();
    moved_here.git(&["branch", "-f", "feat/x", "feat/b"]);

    for (repo, branch, other) in [
        (renamed, "feat/b-v2", "bak"),
        (moved_here, "feat/b", "feat/x"),
    ] {
        let tips = [branch, other].map(|name| repo.tip(name));
        let after = repo.after(PostLandRestackMode::Auto, &FREE);
        let (got, note) = status(&after, branch);
        assert_eq!(got, RestackStatus::Suggested, "{branch}: {note}");
        assert!(note.contains(branch) && note.contains(other), "{note}");
        assert_eq!([branch, other].map(|name| repo.tip(name)), tips);
    }
}

/// The others on its commit are gone. That does not say it was the branch.
#[test]
fn the_last_of_several_is_still_only_suggested() {
    let repo = Repo::new();
    let cut = repo.tip("feat/parent");
    let tip = repo.child("bak", "feat/parent");
    GitWriter::set_stack_entry(repo.path(), "bak", "feat/parent", Some(&cut), true).unwrap();
    let after = repo.after(PostLandRestackMode::Auto, &FREE);
    let (got, note) = status(&after, "bak");
    assert_eq!(got, RestackStatus::Suggested, "{note}");
    assert!(note.contains("one of several"), "{note}");
    assert_eq!(repo.tip("bak"), tip);
    let saved = GitWriter::read_stack_metadata(repo.path()).unwrap();
    assert!(saved["bak"].one_of_several, "{saved:?}");
}

/// `feat/b2` has no commits of its own yet, and `feat/c` is recorded on it. Saving
/// where `feat/c` was cut used to record it on `feat/b` instead.
#[test]
fn a_recorded_parent_on_the_same_commit_is_kept() {
    let repo = Repo::new();
    let record = |branch: &str, parent: &str| {
        let base = repo.tip(parent);
        GitWriter::set_stack_parent(repo.path(), branch, parent, Some(&base)).unwrap();
    };
    repo.child("feat/b", "feat/parent");
    record("feat/b", "feat/parent");
    repo.cut("feat/b2", "feat/b");
    record("feat/b2", "feat/b");
    repo.child("feat/c", "feat/b2");
    record("feat/c", "feat/b2");
    let before = GitWriter::read_stack_metadata(repo.path()).unwrap();
    repo.after(PostLandRestackMode::Suggest, &FREE);
    let saved = GitWriter::read_stack_metadata(repo.path()).unwrap();
    for branch in ["feat/b2", "feat/c"] {
        assert_eq!(saved[branch], before[branch], "{branch}");
    }
    assert_eq!(saved["feat/b"].parent_branch, "main");
}

/// Waylode records a backup that it made as cut from the branch. That says which
/// one is the branch as well, and the record is not overwritten.
#[test]
fn a_backup_that_is_recorded_on_the_branch_stays_there() {
    let repo = with_backup("bak", false);
    let tip = repo.tip("feat/b");
    GitWriter::set_stack_parent(repo.path(), "bak", "feat/b", Some(&tip)).unwrap();
    let before = GitWriter::read_stack_metadata(repo.path()).unwrap();
    let after = repo.after(PostLandRestackMode::Auto, &FREE);
    assert_eq!(status(&after, "feat/b").0, RestackStatus::Restacked);
    assert_eq!(status(&after, "bak").0, RestackStatus::Kept);
    assert_eq!(repo.tip("bak"), tip);
    let saved = GitWriter::read_stack_metadata(repo.path()).unwrap();
    assert_eq!(saved["bak"], before["bak"]);
}

/// `inner` sits inside the commits of `feat/child`, whose stack does not record
/// it. Restacked one by one, `feat/child` would no longer contain it.
#[test]
fn a_chain_with_an_unrecorded_branch_inside_is_only_suggested() {
    let repo = Repo::new();
    let base = repo.tip("feat/parent");
    repo.child("feat/child", "feat/parent");
    repo.cut("inner", "feat/child");
    repo.commit("feat/child", "second.txt", "second\n");
    GitWriter::set_stack_parent(repo.path(), "feat/child", "feat/parent", Some(&base)).unwrap();
    repo.child("feat/apart", "feat/parent");
    let tips = [repo.tip("feat/child"), repo.tip("inner")];

    let after = repo.after(PostLandRestackMode::Auto, &FREE);
    let (got, note) = status(&after, "feat/child");
    assert_eq!(got, RestackStatus::Suggested, "{note}");
    assert!(note.contains("'inner'"), "{note}");
    assert_eq!([repo.tip("feat/child"), repo.tip("inner")], tips);
    assert_eq!(status(&after, "feat/apart").0, RestackStatus::Restacked);
    assert!(is_ancestor(repo.path(), "inner", "feat/child").unwrap());

    // By hand they move together.
    let plan = crate::engine::stack_restack::plan(repo.path(), "feat/child", "main", &base);
    let moves: Vec<String> = plan.unwrap().moves.into_iter().map(|m| m.branch).collect();
    assert_eq!(moves, ["inner", "feat/child"]);
}

/// The landed branch is the only trace of where the child was cut, so it stays
/// when that could not be written down.
#[test]
fn the_landed_branch_is_kept_when_the_fork_point_cannot_be_saved() {
    let repo = Repo::new();
    repo.child("feat/child", "feat/parent");
    let stack = repo.land_parent();
    let stacks = repo.path().join(".git/gitpulse/stacks.json");
    std::fs::create_dir_all(&stacks).unwrap();
    for mode in [PostLandRestackMode::Suggest, PostLandRestackMode::Auto] {
        let after = repo.after_with(mode, Ok(stack.clone()), &FREE);
        assert!(after.keep_landed.is_some(), "{mode:?}: {after:?}");
        assert!(after.record_id.is_none(), "{mode:?}: {after:?}");
    }
    let after = repo.after_with(
        PostLandRestackMode::Suggest,
        Err("the commit walk stopped".into()),
        &FREE,
    );
    let kept = after.keep_landed.expect("kept");
    assert!(kept.contains("the commit walk stopped"), "{kept}");
}

/// Lands `feat/parent` as a new commit on `main`, with `feat/child` and
/// `feat/grandchild` stacked on it. `before` runs before the grandchild is cut,
/// `during` between reading the stack and the landing. No checkout moves.
fn landed_with_two_on_top(
    before: impl Fn(&Repo),
    during: impl Fn(&Repo),
) -> (Repo, Vec<StackedBranchNode>) {
    let repo = Repo::new();
    repo.child("feat/child", "feat/parent");
    before(&repo);
    repo.child("feat/grandchild", "feat/child");
    let stack = repo.stack();
    during(&repo);
    let landed = repo.git(&[
        "commit-tree",
        "feat/parent^{tree}",
        "-p",
        "main",
        "-m",
        "landed",
    ]);
    repo.git(&["update-ref", "refs/heads/main", &landed]);
    (repo, stack)
}

/// Each reason to leave a branch alone, and that it really is: same tip, same
/// files, no rebase under way, and its restack still on offer. It is for
/// exactly `why`, and the grandchild waits for the child.
fn left_alone(
    (repo, stack): (Repo, Vec<StackedBranchNode>),
    expected: RestackStatus,
    why: &str,
) -> Repo {
    let before = (repo.tip("feat/child"), repo.files("feat/child"));
    let grandchild = repo.tip("feat/grandchild");

    let after = repo.after_with(PostLandRestackMode::Auto, Ok(stack), &FREE);
    let (got, note) = status(&after, "feat/child");
    assert_eq!(got, expected, "{note}");
    assert!(note.contains(why), "another reason: {note}");
    if why != MOVED {
        assert_eq!((repo.tip("feat/child"), repo.files("feat/child")), before);
    }
    let (got, note) = status(&after, "feat/grandchild");
    assert_eq!(got, RestackStatus::Skipped, "{note}");
    assert!(note.contains("feat/child"), "{note}");
    assert_eq!(repo.tip("feat/grandchild"), grandchild);
    let meta = GitWriter::read_stack_metadata(repo.path()).unwrap();
    assert_eq!(meta["feat/child"].parent_branch, "main");
    assert!(after.keep_landed.is_none(), "the landing stands");
    repo
}

const MOVED: &str = "it moved after the restack was planned";

/// The control: without anything in the way, both are rewritten.
#[test]
fn with_nothing_in_the_way_both_branches_are_restacked() {
    let (repo, stack) = landed_with_two_on_top(|_| {}, |_| {});
    let tips = [repo.tip("feat/child"), repo.tip("feat/grandchild")];
    let after = repo.after_with(PostLandRestackMode::Auto, Ok(stack), &FREE);
    for (branch, tip) in ["feat/child", "feat/grandchild"].iter().zip(tips) {
        let (got, note) = status(&after, branch);
        assert_eq!(got, RestackStatus::Restacked, "{branch}: {note}");
        assert_ne!(repo.tip(branch), tip, "{branch}");
    }
}

#[test]
fn a_branch_with_a_merge_commit_is_left_alone() {
    let stack = landed_with_two_on_top(
        |repo| {
            repo.child("side", "main");
            let at = repo.worktree("feat/child");
            git_text(&at, &["merge", "-q", "--no-ff", "--no-commit", "side"]).unwrap();
            std::fs::write(at.join("only-in-merge.txt"), "by hand").unwrap();
            git_text(&at, &["add", "-A"]).unwrap();
            git_text(&at, &["commit", "-q", "-m", "merge side"]).unwrap();
        },
        |_| {},
    );
    left_alone(stack, RestackStatus::Suggested, "merge commit");
}

/// Pushed to a real remote from a clone that follows `main` only, which leaves
/// nothing but the upstream, and pushed and then amended, which leaves nothing
/// of the branch's commits on the remote.
#[test]
fn a_pushed_branch_is_left_alone() {
    for amended in [false, true] {
        let remote = tempfile::tempdir().unwrap();
        let at = remote.path().to_str().unwrap().to_string();
        crate::engine::git_cli::git_global(&["init", "-q", "--bare", &at]).unwrap();
        let (repo, stack) = landed_with_two_on_top(
            |repo| {
                repo.git(&["remote", "add", "origin", &at]);
                if amended {
                    repo.git(&["push", "-q", "origin", "feat/child"]);
                    let held = repo.worktree("feat/child");
                    git_text(&held, &["commit", "-q", "--amend", "-m", "said better"]).unwrap();
                    repo.git(&["worktree", "remove", held.to_str().unwrap()]);
                } else {
                    let only_main = "+refs/heads/main:refs/remotes/origin/main";
                    repo.git(&["config", "remote.origin.fetch", only_main]);
                    repo.git(&["push", "-q", "-u", "origin", "feat/child"]);
                }
            },
            |_| {},
        );
        let own = "feat/parent..feat/child";
        let not_there = repo.git(&["rev-list", "--count", own, "--not", "--remotes"]);
        assert_eq!(
            not_there, "1",
            "amended: {amended}: no commit shows the push"
        );
        left_alone((repo, stack), RestackStatus::Suggested, "already pushed");
    }
}

/// `git replay` copies commits without their signature.
#[test]
fn a_branch_with_a_signed_commit_is_left_alone() {
    let stack = landed_with_two_on_top(
        |repo| {
            restack_facts::tests::sign(repo, "feat/child");
        },
        |_| {},
    );
    left_alone(stack, RestackStatus::Suggested, "drops signatures");
}

/// Git lists a worktree in the middle of a rebase or bisect as detached. The
/// branch was rewritten then, and `rebase --abort` put its old tip back on top.
#[test]
fn a_branch_in_the_middle_of_a_rebase_or_bisect_is_left_alone() {
    type Start = fn(&Path);
    let ways: [(&str, Start); 3] = [
        ("a rebase in", |at| {
            restack_facts::tests::stop_rebase(at, &["--merge"])
        }),
        ("a rebase in", |at| {
            restack_facts::tests::stop_rebase(at, &["--apply"])
        }),
        ("a bisect in", |at| {
            git_text(at, &["bisect", "start", "HEAD", "HEAD~2"]).unwrap();
        }),
    ];
    for (why, start) in ways {
        for linked in [false, true] {
            let at = std::cell::RefCell::new(PathBuf::new());
            let (repo, stack) = landed_with_two_on_top(
                |repo| {
                    repo.commit("feat/child", "base.txt", "theirs\n");
                },
                |repo| {
                    repo.commit("main", "base.txt", "ours\n");
                    if linked {
                        *at.borrow_mut() = repo.worktree("feat/child");
                    } else {
                        repo.git(&["checkout", "-q", "feat/child"]);
                        *at.borrow_mut() = repo.path().to_path_buf();
                    }
                    start(&at.borrow());
                },
            );
            let tip = repo.tip("feat/child");
            let at = at.into_inner();
            let under_way = git_text(&at, &["status"]).unwrap();
            let _repo = left_alone((repo, stack), RestackStatus::Skipped, why);
            assert_eq!(git_text(&at, &["status"]).unwrap(), under_way);
            // Whoever started it can still end it, and has the branch as it was.
            let end = if why.contains("bisect") {
                ["bisect", "reset"]
            } else {
                ["rebase", "--abort"]
            };
            git_text(&at, &end).unwrap();
            assert_eq!(
                git_text(&at, &["rev-parse", "feat/child"]).unwrap().trim(),
                tip
            );
        }
    }
}

/// A branch without commits of its own is new, or it keeps the old commits of the
/// landed one as a backup. This used to move it, and after a squash the landed
/// branch goes: then no branch had those commits any more. On the landed commit
/// itself it was not mentioned either. A person can still move it.
#[test]
fn a_branch_without_commits_of_its_own_is_not_moved_unasked() {
    for behind in [true, false] {
        for recorded in [true, false] {
            let case = format!("behind: {behind}, recorded: {recorded}");
            let repo = Repo::new();
            repo.commit("feat/parent", "more.txt", "more\n");
            let from = if behind {
                "feat/parent~1"
            } else {
                "feat/parent"
            };
            repo.cut("a-old", from);
            let kept = repo.tip("a-old");
            if recorded {
                GitWriter::set_stack_parent(repo.path(), "a-old", "feat/parent", Some(&kept))
                    .unwrap();
            }
            repo.child("feat/child", "feat/parent");
            let after = repo.after(PostLandRestackMode::Auto, &FREE);
            if behind && !recorded {
                // Then the landed branch sat on it, and it is no part of this.
                assert!(!after.steps.iter().any(|step| step.branch == "a-old"));
                assert_eq!(repo.tip("a-old"), kept, "{case}");
                continue;
            }
            let (got, note) = status(&after, "a-old");
            assert_eq!(got, RestackStatus::Suggested, "{case}: {note}");
            for told in ["it starts from the current main", "Is it a backup?"] {
                assert!(note.contains(told), "{case}: {note}");
            }
            assert_eq!(repo.tip("a-old"), kept, "{case}");
            // The other direction: one with work of its own still moves.
            assert_eq!(status(&after, "feat/child").0, RestackStatus::Restacked);
            assert!(after.keep_landed.is_none(), "{case}: {after:?}");
            let saved = &GitWriter::read_stack_metadata(repo.path()).unwrap()["a-old"];
            assert_eq!(saved.parent_branch, "main", "{case}");
            assert_eq!(saved.base_oid.as_ref(), Some(&kept), "{case}");

            // By hand it goes, once the person has read what it means.
            let plan = crate::engine::stack_restack::plan(repo.path(), "a-old", "main", &kept);
            let plan = plan.unwrap();
            assert!(plan.only_moves_along(), "{case}: {plan:?}");
            let told = plan.warnings.join(" ");
            assert!(told.contains("feat/parent: "), "{case}: {told}");
            // An agent has no question to read, so it is told in the answer.
            let answer = crate::mcp::handle_tool_call(
                "waylode_stack_restack",
                &serde_json::json!({
                    "repo_path": repo.arg(), "branch": "a-old", "onto": "main", "fork_point": kept,
                }),
            )
            .unwrap();
            let told = answer["warnings"][0].as_str().unwrap();
            assert!(told.contains("the same as 'main'"), "{case}: {told}");
            crate::engine::stack_restack::apply(repo.arg(), repo.path(), &plan, &FREE).unwrap();
            assert_eq!(repo.tip("a-old"), repo.tip("main"), "{case}");
        }
    }

    // Should one get as far as the run after all, not held back by the plan, it fails
    // there and stays: a replay that copies nothing is no restack.
    let repo = Repo::new();
    repo.cut("feat/fresh", "feat/parent");
    let tip = repo.tip("feat/fresh");
    repo.land_parent();
    let step = Step {
        branch: "feat/fresh".to_string(),
        onto: "main".to_string(),
        sits_on: "main".to_string(),
        fork_point: tip.clone(),
        old_tip: tip.clone(),
        held: None,
        one_of_several: false,
    };
    let record = run(repo.arg(), repo.path(), "main", &[step], &FREE).unwrap();
    assert_eq!(record.steps[0].status, RestackStatus::Failed);
    let note = record.steps[0].note.as_deref().unwrap();
    assert!(
        note.contains("no commits of 'feat/fresh' to copy"),
        "{note}"
    );
    assert_eq!(record.steps[0].new_tip, None);
    assert_eq!(repo.tip("feat/fresh"), tip);
}

/// `feat/b` got one more commit after its backup was made and recorded on it. Each
/// used to sit on the other: after the landing neither of them was mentioned, nor
/// what sits on top, and where they were cut was not saved.
#[test]
fn a_backup_one_commit_back_hides_nothing() {
    for mode in [PostLandRestackMode::Suggest, PostLandRestackMode::Auto] {
        let repo = Repo::new();
        let cut = repo.tip("feat/parent");
        let kept = repo.child("feat/b", "feat/parent");
        repo.cut("bak", "feat/b");
        GitWriter::set_stack_parent(repo.path(), "bak", "feat/b", Some(&kept)).unwrap();
        repo.commit("feat/b", "second.txt", "second\n");
        repo.child("feat/c", "feat/b");
        let after = repo.after(mode, &FREE);
        for branch in ["feat/b", "feat/c", "bak"] {
            let (got, note) = status(&after, branch);
            assert_ne!(got, RestackStatus::Restacked, "{mode:?} {branch}: {note}");
        }
        assert_eq!(repo.tip("bak"), kept, "{mode:?}");
        let saved = GitWriter::read_stack_metadata(repo.path()).unwrap();
        assert_eq!(saved["feat/b"].parent_branch, "main", "{mode:?}");
        assert_eq!(saved["feat/b"].base_oid.as_ref(), Some(&cut), "{mode:?}");
        assert_eq!(saved["feat/c"].parent_branch, "feat/b", "{mode:?}");
        assert_eq!(saved["bak"].parent_branch, "feat/b", "{mode:?}");
        assert!(after.keep_landed.is_none(), "{mode:?}: {after:?}");
    }
}

#[test]
fn a_branch_in_the_main_checkout_is_left_alone() {
    let stack = landed_with_two_on_top(
        |_| {},
        |repo| {
            repo.git(&["checkout", "-q", "feat/child"]);
        },
    );
    left_alone(stack, RestackStatus::Skipped, "main checkout");
}

#[test]
fn a_branch_with_uncommitted_changes_is_left_alone() {
    let stack = landed_with_two_on_top(
        |_| {},
        |repo| {
            let at = repo.worktree("feat/child");
            std::fs::write(at.join("notes.txt"), "mine").unwrap();
        },
    );
    left_alone(stack, RestackStatus::Skipped, "uncommitted changes");
}

#[test]
fn a_branch_an_agent_has_claimed_is_left_alone() {
    let stack = landed_with_two_on_top(
        |_| {},
        |repo| {
            crate::engine::agent_bus::register_or_update_lane(
                repo.arg(),
                "claude:busy",
                "feat/child",
                None,
                &[],
                &[],
                &[],
            )
            .unwrap();
        },
    );
    left_alone(stack, RestackStatus::Skipped, "claude:busy");
}

#[test]
fn a_branch_that_moved_since_it_was_planned_is_left_alone() {
    let stack = landed_with_two_on_top(
        |_| {},
        |repo| {
            let (path, tip) = (repo.path().to_path_buf(), repo.tip("main"));
            between(move |branch| {
                let name = format!("refs/heads/{branch}");
                git_text(&path, &["update-ref", &name, &tip]).unwrap();
            });
        },
    );
    left_alone(stack, RestackStatus::Skipped, MOVED);
    BETWEEN.with(|slot| slot.borrow_mut().take());
}

/// An agent that starts after the check cannot get in: Waylode refuses its claim
/// and its launch, and one started some other way is seen by the second check.
#[test]
fn an_agent_that_starts_between_the_check_and_the_rewrite_is_refused_or_seen() {
    let repo = Repo::new();
    repo.child("feat/child", "feat/parent");
    repo.worktree("feat/child");
    let started = std::rc::Rc::new(RefCell::new(None));
    let (seen, path) = (std::rc::Rc::clone(&started), repo.arg().to_string());
    between(move |branch| {
        let claim = crate::engine::agent_bus::register_or_update_lane(
            &path,
            "claude:late",
            branch,
            None,
            &[],
            &[],
            &[],
        );
        *seen.borrow_mut() = Some(claim.expect_err("the branch is held").message().to_string());
    });
    let after = repo.after(PostLandRestackMode::Auto, &FREE);
    let refusal = started.borrow().clone().expect("it tried");
    assert!(refusal.contains("restacking 'feat/child'"), "{refusal}");
    assert_eq!(status(&after, "feat/child").0, RestackStatus::Restacked);
    crate::engine::agent_bus::register_or_update_lane(
        repo.arg(),
        "claude:late",
        "feat/child",
        None,
        &[],
        &[],
        &[],
    )
    .expect("the hold is gone afterwards");

    let repo = Repo::new();
    let tip = repo.child("feat/child", "feat/parent");
    repo.worktree("feat/child");
    let running = std::rc::Rc::new(std::cell::Cell::new(false));
    let start = std::rc::Rc::clone(&running);
    between(move |_| start.set(true));
    let after = repo.after(
        PostLandRestackMode::Auto,
        &Checks {
            auto_resolve: false,
            gate: &|_| Ok(()),
            worktree_free: &|_| match running.get() {
                true => Err("its worktree is in use: pid 1".to_string()),
                false => Ok(()),
            },
        },
    );
    BETWEEN.with(|slot| slot.borrow_mut().take());
    assert_eq!(status(&after, "feat/child").0, RestackStatus::Skipped);
    assert_eq!(repo.tip("feat/child"), tip);
}

/// The line with every value replaced by its kind: what a gate's closed list has.
pub(in crate::engine) fn form(command: &GateArgv<'_>) -> String {
    let is_oid = |word: &str| word.len() >= 40 && word.bytes().all(|b| b.is_ascii_hexdigit());
    let shown: Vec<String> = command
        .full()
        .into_iter()
        .map(|word| match word.split_once("..") {
            Some((base, tip)) if is_oid(base) && tip.starts_with("refs/heads/") => {
                "<oid>..<head>".to_string()
            }
            _ if is_oid(word) => "<oid>".to_string(),
            _ => word.to_string(),
        })
        .collect();
    shown.join(" ")
}

/// The branch, its index and its files.
fn state(repo: &Repo, branch: &str, at: &Path) -> (String, String, String, String) {
    let read = |args: &[&str]| git_text(at, args).unwrap();
    (
        repo.tip(branch),
        read(&["ls-files", "-s"]),
        read(&["status", "--porcelain", "--ignored"]),
        read(&["diff", "HEAD"]),
    )
}

/// These are the forms the policy's closed list has. A new or changed one is
/// refused by every installed Manvi until its list has it too.
#[test]
fn a_gate_that_refuses_any_one_command_leaves_everything_as_it_was() {
    let forms = [
        "git replay --ref-action=print --onto <oid> <oid>..<head>",
        "git update-ref --stdin",
        "git update-ref --stdin",
        "git update-index -q --refresh",
        "git read-tree -m -u <oid> <oid>",
        "git update-index -q --refresh",
        "git read-tree -m -u <oid> <oid>",
    ];
    for refuse in 0..=forms.len() {
        let repo = Repo::new();
        repo.child("feat/child", "feat/parent");
        let at = repo.worktree("feat/child");
        let before = state(&repo, "feat/child", &at);
        let asked = RefCell::new(Vec::new());
        let after = repo.after(
            PostLandRestackMode::Auto,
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
        let asked = asked.into_inner();
        let Some(refused) = forms.get(refuse) else {
            assert_eq!(asked, forms);
            assert_eq!(status(&after, "feat/child").0, RestackStatus::Restacked);
            continue;
        };
        assert_eq!(asked, forms[..=refuse]);
        assert_eq!(
            status(&after, "feat/child"),
            (RestackStatus::Refused, "not allowed here"),
            "{refused}"
        );
        assert_eq!(state(&repo, "feat/child", &at), before, "{refused}");
        assert!(after.record_id.is_none(), "{refused}: nothing to undo");
    }
}

/// A `git` first on the path that runs `script` and then the real one.
#[cfg(unix)]
pub(in crate::engine) fn wrapped_git(script: &str) -> (tempfile::TempDir, std::ffi::OsString) {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH").unwrap();
    let real = std::env::split_paths(&path)
        .map(|dir| dir.join("git"))
        .find(|git| git.is_file())
        .expect("git is installed");
    let dir = tempfile::tempdir().unwrap();
    let git = dir.path().join("git");
    let text = format!(
        "#!/bin/sh\nhere='{}'\n{script}\nexec '{}' \"$@\"\n",
        dir.path().display(),
        real.display()
    );
    std::fs::write(&git, text).unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
    let dirs = std::iter::once(dir.path().to_path_buf()).chain(std::env::split_paths(&path));
    let joined = std::env::join_paths(dirs).unwrap();
    (dir, joined)
}

/// Both kinds of older Git. A missing command exits with 1, as a conflict does.
#[cfg(unix)]
#[test]
fn a_git_without_replay_is_named_and_leaves_the_branches_alone() {
    for script in [
        r#"case " $* " in *" replay "*) echo "git: 'replay' is not a git command." >&2; exit 1;; esac"#,
        r#"case " $* " in *" replay "*) echo "usage: git replay --onto <newbase>"; exit 129;; esac"#,
    ] {
        let repo = Repo::new();
        let tip = repo.child("feat/child", "feat/parent");
        let stack = repo.land_parent();
        let (dir, path) = wrapped_git(script);
        let after = crate::engine::git_cli::with_test_git_path(&path, || {
            repo.after_with(PostLandRestackMode::Auto, Ok(stack), &FREE)
        });
        let note = after.note.as_deref().expect("the person is told");
        let program = dir.path().join("git").display().to_string();
        for told in [
            "git replay --ref-action",
            "Git 2.53",
            "git version",
            program.as_str(),
        ] {
            assert!(note.contains(told), "{told}: {note}");
        }
        assert_eq!(status(&after, "feat/child").0, RestackStatus::Suggested);
        assert_eq!(repo.tip("feat/child"), tip);
    }
}

/// The checkout cannot follow the branch, so both go back. Every command that
/// ran, those included, is one the gate was asked about.
#[cfg(unix)]
#[test]
fn a_checkout_that_cannot_follow_is_put_back_with_judged_commands_only() {
    let repo = Repo::new();
    repo.child("feat/child", "feat/parent");
    let at = repo.worktree("feat/child");
    let before = state(&repo, "feat/child", &at);
    let stack = repo.land_parent();
    let (dir, path) = wrapped_git(
        r#"case " $* " in
*" replay --ref-action"*|*" update-ref --stdin"*|*" update-index "*|*" read-tree "*) echo "$*" >> "$here/ran";;
esac
case " $* " in *" read-tree "*) if [ ! -e "$here/failed" ]; then : > "$here/failed"; exit 128; fi;; esac"#,
    );
    let judged = RefCell::new(Vec::new());
    let after = crate::engine::git_cli::with_test_git_path(&path, || {
        repo.after_with(
            PostLandRestackMode::Auto,
            Ok(stack),
            &Checks {
                auto_resolve: false,
                gate: &|command| {
                    judged.borrow_mut().push(command.full()[1..].join(" "));
                    Ok(())
                },
                worktree_free: &|_| Ok(()),
            },
        )
    });
    let (got, note) = status(&after, "feat/child");
    assert_eq!(got, RestackStatus::Failed, "{note}");
    assert!(note.contains("rolled back"), "{note}");
    assert!(!note.contains("still in"), "nothing was written: {note}");
    assert_eq!(state(&repo, "feat/child", &at), before);
    let ran = std::fs::read_to_string(dir.path().join("ran")).unwrap();
    let judged = judged.into_inner();
    assert!(
        ran.lines()
            .filter(|l| l.contains("update-ref --stdin"))
            .count()
            == 2,
        "{ran}"
    );
    for line in ran.lines() {
        assert!(
            judged.iter().any(|j| line.ends_with(j.as_str())),
            "not judged: {line}"
        );
    }
}

/// The checkout stops half-way, with one file of the new version written. It is
/// named, because "everything was rolled back" would not be true.
#[cfg(unix)]
#[test]
fn a_file_that_a_failed_move_leaves_behind_is_named() {
    let repo = Repo::new();
    repo.child("feat/child", "feat/parent");
    let at = repo.worktree("feat/child");
    let stack = repo.land_parent();
    repo.commit("main", "written.txt", "of main\n");
    let (_dir, path) = wrapped_git(&format!(
        r#"case " $* " in *" read-tree "*) echo "of main" > '{}/written.txt'; exit 128;; esac"#,
        at.display()
    ));
    let after = crate::engine::git_cli::with_test_git_path(&path, || {
        repo.after_with(PostLandRestackMode::Auto, Ok(stack), &FREE)
    });
    let (got, note) = status(&after, "feat/child");
    assert_eq!(got, RestackStatus::Failed, "{note}");
    assert!(
        note.contains("still in") && note.contains("written.txt"),
        "{note}"
    );
    assert!(note.contains("rollback was incomplete"), "{note}");
}

/// A repository may turn restacking down and never up, and a person's "off"
/// stays off whatever the repository says or whether it is trusted.
#[test]
fn the_mode_is_the_persons_and_a_repository_can_only_lower_it() {
    use PostLandRestackMode::{Auto, Off, Suggest};
    let resolved = |personal: PostLandRestackMode, repo: &Path| {
        crate::engine::land_queue::LandQueueRegistry::new(
            crate::engine::land_queue::LandQueueConfig {
                post_land_restack: personal,
                ..Default::default()
            },
        )
        .resolve_post_land_restack_mode(repo)
    };
    for (asked, results) in [
        ("auto", [Off, Suggest, Auto]),
        ("suggest", [Off, Suggest, Suggest]),
        ("off", [Off, Off, Off]),
    ] {
        let dir = crate::test_support::git_repo();
        std::fs::create_dir_all(dir.path().join(".waylode")).unwrap();
        std::fs::write(
            dir.path().join(".waylode/ci.toml"),
            format!("[land_queue]\npost_land_restack = \"{asked}\"\n"),
        )
        .unwrap();
        crate::test_support::trust_repo(dir.path());
        for (personal, expected) in [Off, Suggest, Auto].into_iter().zip(results) {
            assert_eq!(
                resolved(personal, dir.path()),
                expected,
                "{personal:?}, {asked}"
            );
        }
    }
    let broken = crate::test_support::git_repo();
    std::fs::create_dir_all(broken.path().join(".waylode")).unwrap();
    std::fs::write(broken.path().join(".waylode/ci.toml"), "not toml [").unwrap();
    crate::test_support::trust_repo(broken.path());
    for (personal, expected) in [(Off, Off), (Suggest, Suggest), (Auto, Suggest)] {
        assert_eq!(
            resolved(personal, broken.path()),
            expected,
            "{personal:?}, unreadable"
        );
    }
}

/// Only the app's own commands restack, undo a restack, or save the setting. MCP
/// tools, the command line and hooks have no way to any of it.
#[test]
fn nothing_but_the_app_reaches_the_restack_or_its_setting() {
    fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, found);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                found.push(path);
            }
        }
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    for (name, owners) in [
        (
            "after_landing(",
            &["engine/post_land_restack.rs", "engine/batch_land.rs"][..],
        ),
        // Agents and the command line land through the same code. Without this call
        // it suggests and restacks nothing.
        (
            "restacking_automatically(",
            &["engine/batch_land.rs", "commands/worktrees.rs"][..],
        ),
        ("automatic_restack = ", &["engine/batch_land.rs"][..]),
        (
            "worktree_merge_batch_guarded_with_mode(",
            &["commands/worktrees.rs"][..],
        ),
        (
            "save_post_land_restack(",
            &["tool_config.rs", "commands/restack.rs"][..],
        ),
        (
            "cmd_set_post_land_restack",
            &["commands/restack.rs", "lib.rs"][..],
        ),
        (
            "save_auto_resolve_conflicts(",
            &["tool_config.rs", "commands/restack.rs"][..],
        ),
        (
            "cmd_set_auto_resolve_conflicts",
            &["commands/restack.rs", "lib.rs"][..],
        ),
        // The save that asks, the tests of the unasked one, and the
        // administrator's lock, which can only turn it off.
        (
            "land_queue.auto_resolve_conflicts = ",
            &["tool_config.rs", "enterprise_policy/locks.rs"][..],
        ),
        (
            "cfg.land_queue.auto_resolve_conflicts = false",
            &["enterprise_policy/locks.rs"][..],
        ),
        (
            "cmd_worktree_merge_batch",
            &["commands/worktrees.rs", "lib.rs"][..],
        ),
        // The button, and one test in the other file, counted below.
        (
            "stack_restack::apply(",
            &["commands/history.rs", "engine/git_writer.rs"][..],
        ),
        ("post_land_restack::undo(", &["commands/restack.rs"][..]),
        ("post_land_restack::run(", &[][..]),
        ("land_queue.post_land_restack = ", &["tool_config.rs"][..]),
        // Every way to write the settings: the app's own save, which asks, the mod
        // list, which edits nothing else, and tests in four of the files.
        (
            "save_confirmed(",
            &[
                "tool_config.rs",
                "engine/land_queue.rs",
                "enterprise_policy/locks_tests.rs",
            ][..],
        ),
        (
            "save_confirmed_from(",
            &[
                "tool_config.rs",
                "commands/app.rs",
                "enterprise_policy/locks_tests.rs",
            ][..],
        ),
        (
            "tool_config::update(",
            &[
                "commands/mods.rs",
                "mavi/delegate/tests.rs",
                "workspace/importers.rs",
            ][..],
        ),
        ("tool_config::save(", &["tool_install/mod.rs"][..]),
    ] {
        let mut users: Vec<String> = files
            .iter()
            .filter(|path| !path.ends_with("engine/post_land_restack_tests.rs"))
            .filter(|path| {
                // The whole name: one that only ends like it is something else.
                let source = std::fs::read_to_string(path).unwrap();
                let longer = |c: char| c.is_alphanumeric() || c == '_';
                let mut found = source.match_indices(name);
                found.any(|(at, _)| !source[..at].ends_with(longer))
            })
            .map(|path| {
                path.strip_prefix(&src)
                    .unwrap()
                    .display()
                    .to_string()
                    .replace('\\', "/")
            })
            .collect();
        users.sort_unstable();
        let mut owners = owners.to_vec();
        owners.sort_unstable();
        assert_eq!(users, owners, "{name}");
    }
    let git_writer = std::fs::read_to_string(src.join("engine/git_writer.rs")).unwrap();
    let in_its_tests: Vec<&str> = git_writer.split("stack_restack::apply(").collect();
    assert_eq!(in_its_tests.len(), 2, "one place, in a test");
    let before = in_its_tests[0].rfind("\n    fn ").unwrap();
    assert!(
        in_its_tests[0][before..].contains("fn every_writer_that_records_an_identity"),
        "called from somewhere else"
    );
}

/// Work that `git status` does not show survives: an edit hidden by an index
/// flag, and an ignored file where the landing brings one of the same name.
#[test]
fn work_that_git_status_hides_is_not_overwritten() {
    for hidden in ["--assume-unchanged", "--skip-worktree", "ignored"] {
        let repo = Repo::new();
        repo.child("feat/child", "feat/parent");
        let at = repo.worktree("feat/child");
        let stack = repo.land_parent();
        let (file, content) = if hidden == "ignored" {
            repo.commit("main", "local.cfg", "from main\n");
            std::fs::write(repo.path().join(".git/info/exclude"), "wts/\nlocal.cfg\n").unwrap();
            ("local.cfg", "mine, ignored\n")
        } else {
            repo.commit("main", "base.txt", "from main\n");
            git_text(&at, &["update-index", hidden, "base.txt"]).unwrap();
            ("base.txt", "mine, hidden\n")
        };
        std::fs::write(at.join(file), content).unwrap();
        let before = state(&repo, "feat/child", &at);
        let after = repo.after_with(PostLandRestackMode::Auto, Ok(stack), &FREE);
        let (got, note) = status(&after, "feat/child");
        assert_ne!(got, RestackStatus::Restacked, "{hidden}: {note}");
        assert!(!note.is_empty(), "{hidden}: the person is told why");
        assert_eq!(
            std::fs::read_to_string(at.join(file)).unwrap(),
            content,
            "{hidden}"
        );
        assert_eq!(state(&repo, "feat/child", &at), before, "{hidden}");
    }
}

/// The gate takes its time, and meanwhile an ignored file appears where the
/// landing brings one. Planning the move could not have seen it.
#[test]
fn an_ignored_file_that_appears_while_the_gate_is_asked_is_not_overwritten() {
    let repo = Repo::new();
    repo.child("feat/child", "feat/parent");
    let at = repo.worktree("feat/child");
    let tip = repo.tip("feat/child");
    let stack = repo.land_parent();
    repo.commit("main", "local.cfg", "from main\n");
    std::fs::write(repo.path().join(".git/info/exclude"), "wts/\nlocal.cfg\n").unwrap();
    let after = repo.after_with(
        PostLandRestackMode::Auto,
        Ok(stack),
        &Checks {
            auto_resolve: false,
            gate: &|command| {
                if command.contains(&"update-ref") {
                    std::fs::write(at.join("local.cfg"), "mine, ignored\n").unwrap();
                }
                Ok(())
            },
            worktree_free: &|_| Ok(()),
        },
    );
    let (got, note) = status(&after, "feat/child");
    assert_ne!(got, RestackStatus::Restacked, "{note}");
    assert!(note.contains("local.cfg"), "{note}");
    assert_eq!(repo.tip("feat/child"), tip);
    let kept = std::fs::read_to_string(at.join("local.cfg")).unwrap();
    assert_eq!(kept, "mine, ignored\n");
}

#[test]
fn a_worktree_that_must_be_kept_stops_neither_the_landing_nor_the_restack() {
    // Git refuses to remove a locked worktree without force.
    land_beside_a_kept_worktree(|repo, kept| {
        repo.git(&["worktree", "lock", kept.to_str().unwrap()]);
    });
}

/// Git shows no change in this worktree, and a removal would lose the edit.
#[test]
fn a_landed_worktree_with_an_edit_git_does_not_show_is_kept() {
    for mark in ["--assume-unchanged", "--skip-worktree"] {
        let (_repo, kept, why) = land_beside_a_kept_worktree(|_, kept| {
            git_text(kept, &["update-index", mark, "parent.txt"]).unwrap();
            std::fs::write(kept.join("parent.txt"), "mine, hidden\n").unwrap();
        });
        assert!(why.contains("parent.txt"), "{mark}: {why}");
        assert_eq!(
            std::fs::read_to_string(kept.join("parent.txt")).unwrap(),
            "mine, hidden\n",
            "{mark}"
        );
    }
}

/// The commit in the submodule is nowhere else. Its worktree shows no change.
#[test]
fn a_landed_worktree_whose_submodule_holds_a_commit_is_kept() {
    for registered in [true, false] {
        let library = crate::test_support::git_repo();
        let from = library.path().to_str().unwrap();
        git_text(library.path(), &["config", "user.name", "T"]).unwrap();
        git_text(library.path(), &["config", "user.email", "t@example.com"]).unwrap();
        git_text(
            library.path(),
            &["commit", "-q", "--allow-empty", "-m", "library"],
        )
        .unwrap();
        let (_repo, kept, why) = land_beside_a_kept_worktree(|_, kept| {
            let sub = kept.join("lib");
            let to = sub.to_str().unwrap();
            let file_url = ["-c", "protocol.file.allow=always"];
            if registered {
                let add = ["submodule", "add", "-q", from, "lib"];
                git_text(kept, &[&file_url[..], &add[..]].concat()).unwrap();
            } else {
                // A repository somebody put there and committed as a link.
                let clone = ["clone", "-q", from, to];
                git_text(kept, &[&file_url[..], &clone[..]].concat()).unwrap();
            }
            // A repository of its own, so it needs approval of its own.
            crate::test_support::trust_repo(&sub);
            let identity = ["-c", "user.name=T", "-c", "user.email=t@example.com"];
            let commit = ["commit", "-q", "--allow-empty", "-m", "only here"];
            // Nobody trusted the submodule in Waylode, so this is not its own git.
            crate::test_support::git_in(&sub, &[&identity[..], &commit[..]].concat());
            git_text(kept, &["add", "-A"]).unwrap();
            git_text(kept, &["commit", "-q", "-m", "feat/parent: lib"]).unwrap();
        });
        assert!(why.contains("submodule"), "registered {registered}: {why}");
        assert_eq!(
            crate::test_support::git_stdout(&kept.join("lib"), &["log", "-1", "--format=%s"])
                .trim(),
            "only here",
            "registered {registered}"
        );
    }
}

/// A removal that is refused is part of a normal landing: tried once, told, and
/// in nobody's way. The kept worktree still has its branch checked out. Answers
/// with the repository, the kept worktree and the reason that was given.
fn land_beside_a_kept_worktree(make_it_stay: impl Fn(&Repo, &Path)) -> (Repo, PathBuf, String) {
    let repo = Repo::new();
    let kept = repo.worktree("feat/parent");
    make_it_stay(&repo, &kept);
    repo.child("feat/child", "feat/parent");
    repo.child("feat/other", "main");
    let other = repo.worktree("feat/other");
    repo.commit("main", "later.txt", "later\n");
    for at in [&kept, &other] {
        crate::test_support::trust_repo(at);
    }
    let parent = repo.tip("feat/parent");
    let lane = |branch: &str, at: &Path| crate::commands::WorktreeMergeBatchLane {
        worktree_path: Some(at.to_str().unwrap().to_string()),
        branch: branch.to_string(),
        source_oid: Some(repo.tip(branch)),
        squash: Some(true),
        commit_message: Some(format!("land {branch}")),
        hot_files: None,
        verify_in_scratch: Some(true),
    };
    let removals = RefCell::new(Vec::new());
    let landed = crate::commands::worktree_merge_batch_guarded_with_mode(
        &crate::workbench::WorkbenchState::default(),
        repo.arg(),
        Some("main"),
        &[lane("feat/parent", &kept), lane("feat/other", &other)],
        true,
        &|| Ok(PostLandRestackMode::Auto),
        &|_, argv| {
            if argv.contains(&"remove") {
                removals.borrow_mut().push(argv.join(" "));
            }
            Ok(crate::commands::no_git_verdict())
        },
    )
    .unwrap();

    let outcome = |branch: &str| landed.outcomes.iter().find(|o| o.branch == branch).unwrap();
    let parent_lane = outcome("feat/parent");
    assert!(
        parent_lane.ok && parent_lane.error.is_none(),
        "{parent_lane:?}"
    );
    assert!(!parent_lane.worktree_removed && !parent_lane.branch_deleted);
    let why = parent_lane.removal_error.clone().expect("a reason");
    let other_lane = outcome("feat/other");
    assert!(
        other_lane.ok && other_lane.worktree_removed,
        "{other_lane:?}"
    );
    let removals = removals.into_inner();
    assert_eq!(removals.len(), 2, "one try each: {removals:?}");
    assert!(
        removals.iter().all(|line| !line.contains("--force")),
        "{removals:?}"
    );

    let child = landed
        .restack_steps
        .iter()
        .find(|s| s.branch == "feat/child")
        .unwrap();
    assert_eq!(child.status, RestackStatus::Restacked, "{child:?}");
    assert_eq!(
        repo.git(&["log", "--format=%s", "main..feat/child"])
            .lines()
            .count(),
        1
    );
    // The kept worktree is as it was, and counts as a checkout of its branch.
    assert_eq!(repo.tip("feat/parent"), parent);
    assert_eq!(git_text(&kept, &["status", "--porcelain"]).unwrap(), "");
    let holder = worktree_of(repo.path(), "feat/parent")
        .map_err(|s| s.why)
        .unwrap();
    assert_eq!(
        std::fs::canonicalize(holder.expect("still checked out")).unwrap(),
        std::fs::canonicalize(&kept).unwrap()
    );
    (repo, kept, why)
}

/// A landing takes as long as its checks do. Whoever turns automatic restacking off
/// meanwhile means this landing too.
#[test]
fn turning_it_down_during_a_landing_counts() {
    use PostLandRestackMode::{Auto, Off, Suggest};
    type Read = Result<PostLandRestackMode, CommandError>;
    let unreadable = || Err(CommandError::from("the settings cannot be read"));
    let cases: [(Read, Read, PostLandRestackMode); 5] = [
        (Ok(Auto), Ok(Auto), Auto),
        (Ok(Auto), Ok(Suggest), Suggest),
        (Ok(Auto), Ok(Off), Off),
        (Ok(Auto), unreadable(), Suggest),
        // Turned up: that is for the next landing.
        (Ok(Suggest), Ok(Auto), Suggest),
    ];
    for (before, after, counts) in cases {
        let repo = Repo::new();
        repo.child("feat/child", "feat/parent");
        repo.commit("main", "later.txt", "later\n");
        let tip = repo.tip("feat/child");
        let case = format!("{before:?}, then {after:?}");
        let answers = RefCell::new(vec![after, before]);
        let landed = crate::commands::worktree_merge_batch_guarded_with_mode(
            &crate::workbench::WorkbenchState::default(),
            repo.arg(),
            Some("main"),
            &[crate::commands::WorktreeMergeBatchLane {
                worktree_path: None,
                branch: "feat/parent".to_string(),
                source_oid: Some(repo.tip("feat/parent")),
                squash: Some(true),
                commit_message: Some("land feat/parent".to_string()),
                hot_files: None,
                verify_in_scratch: Some(true),
            }],
            false,
            &|| answers.borrow_mut().pop().expect("asked twice at most"),
            &|_, _| Ok(crate::commands::no_git_verdict()),
        )
        .unwrap();
        assert!(landed.outcomes[0].ok, "{case}: {:?}", landed.outcomes[0]);
        assert!(answers.borrow().is_empty(), "{case}: it was read once");
        assert_eq!(landed.post_land_restack_mode, counts.as_str(), "{case}");
        assert_eq!(repo.tip("feat/child") != tip, counts == Auto, "{case}");
        assert_eq!(landed.restack_steps.is_empty(), counts == Off, "{case}");
    }
}

/// Somebody commits to the landed branch while the ones above it are restacked.
/// The batch asks again after that, so the worktree and the new commit both stay.
#[test]
fn a_landed_branch_that_moves_during_the_batch_is_kept() {
    let repo = Repo::new();
    repo.child("feat/child", "feat/parent");
    let parent = repo.worktree("feat/parent");
    crate::test_support::trust_repo(&parent);
    repo.commit("main", "later.txt", "later\n");
    let landed_tip = repo.tip("feat/parent");
    let late = RefCell::new(None);
    let removals = RefCell::new(Vec::new());
    let landed = crate::commands::worktree_merge_batch_guarded_with_mode(
        &crate::workbench::WorkbenchState::default(),
        repo.arg(),
        Some("main"),
        &[crate::commands::WorktreeMergeBatchLane {
            worktree_path: Some(parent.to_str().unwrap().to_string()),
            branch: "feat/parent".to_string(),
            source_oid: Some(landed_tip.clone()),
            squash: Some(true),
            commit_message: Some("land feat/parent".to_string()),
            hot_files: None,
            verify_in_scratch: Some(true),
        }],
        true,
        &|| Ok(PostLandRestackMode::Auto),
        &|_, argv| {
            if argv.contains(&"replay") && late.borrow().is_none() {
                let tip = repo.commit("feat/parent", "late.txt", "late\n");
                *late.borrow_mut() = Some(tip);
            }
            if argv.contains(&"remove") || argv.contains(&"-D") || argv.contains(&"-d") {
                removals.borrow_mut().push(argv.join(" "));
            }
            Ok(crate::commands::no_git_verdict())
        },
    )
    .unwrap();

    let late = late.into_inner().expect("the restack was judged");
    assert_ne!(late, landed_tip);
    let lane = &landed.outcomes[0];
    assert!(lane.ok, "{lane:?}");
    assert!(!lane.worktree_removed && !lane.branch_deleted, "{lane:?}");
    let why = lane.branch_error.as_deref().expect("a reason");
    assert!(why.contains("has moved since it landed"), "{why}");
    assert_eq!(removals.into_inner(), Vec::<String>::new());
    assert_eq!(repo.tip("feat/parent"), late);
    assert!(parent.join("late.txt").exists());
    let child = &landed.restack_steps[0];
    assert_eq!(child.status, RestackStatus::Restacked, "{child:?}");
}

/// Everything at once, through the command the app runs, on real repositories:
/// a chain of three, a sibling, and one child each that has a merge commit, a
/// live process in its worktree, uncommitted work, and a conflict.
#[test]
fn landing_a_parent_restacks_what_it_can_and_loses_nothing() {
    let repo = Repo::new();
    let chain = ["feat/one", "feat/two", "feat/three"];
    for (branch, from) in chain.iter().zip(["feat/parent", "feat/one", "feat/two"]) {
        repo.child(branch, from);
    }
    repo.child("feat/sibling", "feat/parent");
    repo.child("side", "main");
    repo.child("feat/merged", "feat/parent");
    let passing = tempfile::tempdir().unwrap();
    let at = passing.path().join("wt");
    repo.git(&["worktree", "add", "-q", at.to_str().unwrap(), "feat/merged"]);
    git_text(&at, &["merge", "-q", "--no-ff", "--no-commit", "side"]).unwrap();
    std::fs::write(at.join("only-in-merge.txt"), "by hand\n").unwrap();
    git_text(&at, &["add", "-A"]).unwrap();
    git_text(&at, &["commit", "-q", "-m", "merge side"]).unwrap();
    repo.git(&["worktree", "remove", "--force", at.to_str().unwrap()]);
    repo.child("feat/busy", "feat/parent");
    let busy = repo.worktree("feat/busy");
    repo.child("feat/dirty", "feat/parent");
    let dirty = repo.worktree("feat/dirty");
    std::fs::write(dirty.join("base.txt"), "not committed\n").unwrap();
    repo.cut("feat/conflict", "feat/parent");
    repo.commit("feat/conflict", "base.txt", "theirs\n");
    repo.child("feat/conflict-child", "feat/conflict");
    let parent = repo.worktree("feat/parent");
    crate::test_support::trust_repo(&parent);
    repo.commit("main", "base.txt", "ours\n");

    // Something works in that worktree until its input closes.
    let mut agent = std::process::Command::new("cat")
        .current_dir(&busy)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn_locked()
        .unwrap();

    let restacked = ["feat/one", "feat/two", "feat/three", "feat/sibling"];
    let left = [
        ("feat/merged", RestackStatus::Suggested, "merge commit"),
        ("feat/busy", RestackStatus::Skipped, "in use"),
        ("feat/dirty", RestackStatus::Skipped, "uncommitted changes"),
        ("feat/conflict", RestackStatus::Conflict, "conflict"),
        (
            "feat/conflict-child",
            RestackStatus::Skipped,
            "feat/conflict",
        ),
    ];
    let everything = restacked
        .iter()
        .copied()
        .chain(left.iter().map(|(branch, ..)| *branch));
    let old: BTreeMap<&str, _> = everything
        .map(|branch| (branch, (repo.tip(branch), repo.files(branch))))
        .collect();
    let commits = |range: &str| repo.git(&["log", "--format=%an %ae %ad %s%n%b", range]);
    let work: BTreeMap<&str, String> = restacked
        .iter()
        .map(|branch| (*branch, commits(&format!("feat/parent..{branch}"))))
        .collect();

    let landed = crate::commands::worktree_merge_batch_guarded_with_mode(
        &crate::workbench::WorkbenchState::default(),
        repo.arg(),
        Some("main"),
        &[crate::commands::WorktreeMergeBatchLane {
            worktree_path: Some(parent.to_str().unwrap().to_string()),
            branch: "feat/parent".to_string(),
            source_oid: Some(repo.tip("feat/parent")),
            squash: Some(true),
            commit_message: Some("land feat/parent".to_string()),
            hot_files: None,
            verify_in_scratch: Some(true),
        }],
        true,
        &|| Ok(PostLandRestackMode::Auto),
        &|_, _| Ok(crate::commands::no_git_verdict()),
    );
    drop(agent.stdin.take());
    agent.wait().unwrap();
    let landed = landed.expect("the batch answers");

    // What was not restacked changes nothing about the landing.
    assert!(landed.outcomes[0].ok, "{:?}", landed.outcomes);
    assert!(landed.outcomes[0].worktree_removed, "{:?}", landed.outcomes);
    assert!(landed.outcomes[0].branch_deleted, "{:?}", landed.outcomes);
    let step = |branch: &str| {
        let found = landed
            .restack_steps
            .iter()
            .find(|step| step.branch == branch);
        found
            .unwrap_or_else(|| panic!("{branch}: {:?}", landed.restack_steps))
            .clone()
    };
    assert_eq!(
        landed.restack_steps.len(),
        old.len(),
        "{:?}",
        landed.restack_steps
    );

    for branch in restacked {
        let step = step(branch);
        assert_eq!(step.status, RestackStatus::Restacked, "{step:?}");
        assert_eq!(step.old_tip, old[branch].0);
        assert_eq!(step.new_tip.as_deref(), Some(repo.tip(branch).as_str()));
        // Its files, with nothing but main's own change to base.txt on top.
        let mut expected = old[branch].1.clone();
        expected.insert("base.txt".to_string(), "ours".to_string());
        assert_eq!(repo.files(branch), expected, "{branch}");
        // The same commits by the same people at the same time, and no others.
        assert_eq!(
            commits(&format!("main..{branch}")),
            work[branch],
            "{branch}"
        );
    }
    assert!(is_ancestor(repo.path(), &repo.tip("feat/two"), &repo.tip("feat/three")).unwrap());
    for (branch, expected, why) in left {
        let step = step(branch);
        let note = step.note.as_deref().unwrap_or_default();
        assert_eq!(step.status, expected, "{step:?}");
        assert!(note.contains(why), "{step:?}");
        assert_eq!(
            (repo.tip(branch), repo.files(branch)),
            old[branch],
            "{branch}"
        );
        // The landed branch is gone, and its restack can still be done.
        let base = GitWriter::read_branch_base_oid(repo.path(), branch).unwrap();
        assert_eq!(base.as_deref(), Some(step.fork_point.as_str()), "{branch}");
    }
    assert_eq!(
        std::fs::read_to_string(dirty.join("base.txt")).unwrap(),
        "not committed\n"
    );
    assert_eq!(git_text(&busy, &["status", "--porcelain"]).unwrap(), "");

    let id = landed.restack_id.expect("branches were rewritten");
    assert!(undo(repo.arg(), repo.path(), &id, &FREE).unwrap().undone);
    for (branch, before) in &old {
        assert_eq!(&(repo.tip(branch), repo.files(branch)), before, "{branch}");
    }
}

/// A panic in here, or a snapshot that cannot be taken, changes neither the
/// landing nor a branch.
#[test]
fn a_failure_of_the_restack_is_only_a_note() {
    let repo = Repo::new();
    let tip = repo.child("feat/child", "feat/parent");
    let after = repo.after(
        PostLandRestackMode::Auto,
        &Checks {
            auto_resolve: false,
            gate: &|_| panic!("the gate broke"),
            worktree_free: &|_| Ok(()),
        },
    );
    assert!(
        after.note.is_some() && after.keep_landed.is_some(),
        "{after:?}"
    );
    assert_eq!(repo.tip("feat/child"), tip);
    crate::engine::agent_bus::register_or_update_lane(
        repo.arg(),
        "claude:next",
        "feat/child",
        None,
        &[],
        &[],
        &[],
    )
    .expect("the hold did not outlive the panic");
}

/// The conflicting child sits in a worktree with a repository in it that Waylode
/// knows nothing about. Nothing runs there, so nothing there can be undone wrong.
#[test]
fn a_conflict_stops_its_chain_only_and_runs_nothing_in_the_worktree() {
    let repo = Repo::new();
    repo.child("feat/a-good", "feat/parent");
    repo.cut("feat/bad", "feat/parent");
    repo.commit("feat/bad", "base.txt", "bad\n");
    repo.child("feat/bad-child", "feat/bad");
    repo.child("feat/z-good", "feat/parent");
    let at = repo.worktree("feat/bad");
    std::fs::write(repo.path().join(".git/info/exclude"), "wts/\nnested/\n").unwrap();
    let nested = at.join("nested");
    crate::engine::git_cli::git_global(&["init", "-q", nested.to_str().unwrap()]).unwrap();
    std::fs::write(nested.join("work.txt"), "somebody's").unwrap();
    let before = (repo.tip("feat/bad"), repo.tip("feat/bad-child"));

    let stack = repo.stack();
    repo.git(&["merge", "-q", "--squash", "feat/parent"]);
    std::fs::write(repo.path().join("base.txt"), "changed on main\n").unwrap();
    repo.git(&["commit", "-qam", "feat/parent (squashed)"]);
    let ran = RefCell::new(Vec::new());
    let after = repo.after_with(
        PostLandRestackMode::Auto,
        Ok(stack),
        &Checks {
            auto_resolve: false,
            gate: &|argv| {
                let words = argv.iter().map(|word| word.to_string());
                ran.borrow_mut().extend(words);
                Ok(())
            },
            worktree_free: &|_| Ok(()),
        },
    );
    assert_eq!(status(&after, "feat/bad").0, RestackStatus::Conflict);
    assert_eq!(status(&after, "feat/bad-child").0, RestackStatus::Skipped);
    assert_eq!(status(&after, "feat/a-good").0, RestackStatus::Restacked);
    assert_eq!(status(&after, "feat/z-good").0, RestackStatus::Restacked);
    assert_eq!((repo.tip("feat/bad"), repo.tip("feat/bad-child")), before);
    assert!(crate::engine::repo_op::detect(&at).unwrap().is_none());
    assert_eq!(git_text(&at, &["status", "--porcelain"]).unwrap(), "");
    assert_eq!(
        std::fs::read_to_string(nested.join("work.txt")).unwrap(),
        "somebody's"
    );
    for word in ["rebase", "--abort", "--continue", "--skip", "--quit"] {
        assert!(!ran.borrow().iter().any(|w| w == word), "{word}: {ran:?}");
    }
}

/// `feat/parent` has landed, and then `feat/child` and main have both added an import.
fn child_over_imports(child_in_worktree: bool) -> (Repo, Vec<StackedBranchNode>) {
    let source = |name: &str| format!("use std::fmt;\n{name}\nfn main() {{}}\n");
    let repo = Repo::new();
    repo.commit("feat/parent", "src.rs", &source(""));
    repo.cut("feat/child", "feat/parent");
    repo.commit("feat/child", "src.rs", &source("use std::io;\n"));
    if child_in_worktree {
        repo.worktree("feat/child");
    }
    let stack = repo.land_parent();
    repo.commit("main", "src.rs", &source("use std::fs;\n"));
    (repo, stack)
}

const BY_RULE: Checks<'static> = Checks {
    auto_resolve: true,
    ..FREE
};

/// Killed after the branch moved, or the checkout cannot follow and the branch cannot
/// go back either. The branch is on text nobody has read, and used to say only that
/// something else had gone wrong.
#[cfg(unix)]
#[test]
fn a_child_left_on_settled_files_still_names_them() {
    let named = "src.rs (added imports)";
    let (repo, stack) = child_over_imports(true);
    crate::engine::git_writer::CRASH_AFTER_REFS.set(true);
    let after = repo.after_with(PostLandRestackMode::Auto, Ok(stack), &BY_RULE);
    assert!(after.note.is_some(), "{after:?}");
    let found = records(repo.path()).unwrap().remove(0);
    let step = &found.steps[0];
    let note = step.note.as_deref().unwrap();
    assert_eq!(step.settled[0].path, "src.rs");
    assert!(
        note.contains(named) && note.contains("may still show"),
        "{note}"
    );
    // Seen and put aside, it keeps them. Put back, there are none.
    acknowledge(repo.path(), &found.id).unwrap();
    let kept = records(repo.path()).unwrap().remove(0);
    assert_eq!(kept.steps[0].settled, step.settled);
    let undone = undo(repo.arg(), repo.path(), &found.id, &FREE).unwrap();
    assert!(undone.undone, "{undone:?}");
    assert!(undone.steps[0].settled.is_empty(), "{undone:?}");

    for stuck in [true, false] {
        let (repo, stack) = child_over_imports(true);
        let before = repo.tip("feat/child");
        let (dir, path) = wrapped_git(
            r#"case " $* " in
*" read-tree "*) exit 128;;
*" update-ref --stdin"*) if [ -e "$here/moved" ] && [ -e "$here/stuck" ]; then exit 1; fi; : > "$here/moved";;
esac"#,
        );
        if stuck {
            std::fs::write(dir.path().join("stuck"), "").unwrap();
        }
        let after = crate::engine::git_cli::with_test_git_path(&path, || {
            repo.after_with(PostLandRestackMode::Auto, Ok(stack), &BY_RULE)
        });
        let (state, note) = status(&after, "feat/child");
        assert_eq!(state, RestackStatus::Failed, "{note}");
        assert_eq!(repo.tip("feat/child") != before, stuck, "{note}");
        assert_eq!(note.contains(named), stuck, "{note}");
        assert_eq!(after.steps[0].settled.is_empty(), !stuck, "{after:?}");
        assert!(
            note.contains("rollback") || note.contains("rolled back"),
            "{note}"
        );
    }
}

/// A record that is too large to be read again is not written: it would hide the others.
#[test]
fn a_record_that_could_not_be_read_again_is_refused() {
    let (repo, stack) = child_over_imports(false);
    repo.after_with(PostLandRestackMode::Auto, Ok(stack), &BY_RULE);
    let store = Store::open(repo.path()).unwrap();
    let mut record = store.read_all().unwrap().remove(0);
    let file = record.steps[0].settled[0].clone();
    record.steps[0].settled = vec![file; RECORD_CAP_BYTES / 16];
    let refused = store.write(&record).unwrap_err();
    assert!(refused.message().contains("too large"), "{refused:?}");
    assert_eq!(store.read_all().unwrap().len(), 1);
}

/// The child and main have both added an import. Its step names the file then.
#[test]
fn a_landing_settles_a_conflict_of_a_child_only_when_that_is_on() {
    for on in [false, true] {
        let (repo, stack) = child_over_imports(false);
        let before = repo.tip("feat/child");
        let checks = Checks {
            auto_resolve: on,
            ..FREE
        };
        let after = repo.after_with(PostLandRestackMode::Auto, Ok(stack), &checks);
        let (state, note) = status(&after, "feat/child");
        if on {
            assert_eq!(state, RestackStatus::Restacked, "{note}");
            assert!(note.contains("src.rs (added imports)"), "{note}");
            assert_eq!(repo.git(&["rev-parse", "feat/child^"]), repo.tip("main"));
        } else {
            assert_eq!(state, RestackStatus::Conflict, "{note}");
            assert_eq!(repo.tip("feat/child"), before);
        }
    }
}

/// One that has moved since stays, and so does what it is stacked on. The lower ones
/// used to go back alone, and the upper one then had the restacked copies of their
/// commits as its own.
#[test]
fn undo_puts_the_chain_back_as_a_whole_or_not_at_all() {
    let repo = Repo::new();
    let chain = ["feat/one", "feat/two", "feat/three"];
    for (branch, from) in chain.iter().zip(["feat/parent", "feat/one", "feat/two"]) {
        repo.child(branch, from);
    }
    let at = repo.worktree("feat/two");
    let before: Vec<String> = chain.iter().map(|b| repo.tip(b)).collect();
    let after = repo.after(PostLandRestackMode::Auto, &FREE);
    for (step, old) in after.steps.iter().zip(&before) {
        assert_eq!(step.status, RestackStatus::Restacked, "{step:?}");
        assert_eq!(&step.old_tip, old);
        assert_eq!(
            step.new_tip.as_deref(),
            Some(repo.tip(&step.branch).as_str())
        );
    }
    let record = records(repo.path()).unwrap().remove(0);
    assert_eq!(Some(&record.id), after.record_id.as_ref());
    // The old tips do not depend on a reflog.
    for old in &before {
        assert!(is_ancestor(repo.path(), old, &record.snapshot_ref).unwrap());
    }

    let restacked: Vec<String> = chain.iter().map(|b| repo.tip(b)).collect();
    let moved = repo.commit("feat/three", "later.txt", "work since\n");
    let undone = undo(repo.arg(), repo.path(), &record.id, &FREE).unwrap();
    assert!(!undone.undone && undone.undo_held);
    assert_eq!(repo.tip("feat/one"), restacked[0]);
    assert_eq!(repo.tip("feat/two"), restacked[1]);
    assert_eq!(repo.tip("feat/three"), moved);
    let below = "not put back: a branch that is stacked on it stays";
    let expected = [below, below, "not put back: it has moved since"];
    for (step, expected) in undone.steps.iter().zip(expected) {
        assert_eq!(step.note.as_deref(), Some(expected));
    }

    // Once it is where the restack left it, all of them go back.
    repo.git(&["update-ref", "refs/heads/feat/three", &restacked[2]]);
    let undone = undo(repo.arg(), repo.path(), &record.id, &FREE).unwrap();
    assert!(undone.undone && !undone.undo_held, "{undone:?}");
    assert_eq!(undone.undo_left, Vec::<String>::new());
    let back: Vec<String> = chain.iter().map(|b| repo.tip(b)).collect();
    assert_eq!(back, before);
    assert_eq!(git_text(&at, &["status", "--porcelain"]).unwrap(), "");
    assert!(at.join("feat-two.txt").exists());
}

/// A crash after the branch moved and before its worktree did, once between those
/// two steps of a real restack. All of the landed work is staged for deletion then.
/// An undo used to refuse because of that.
#[test]
fn undo_after_a_crash_between_the_branch_and_its_worktree_moves_only_the_branch() {
    let repo = Repo::new();
    repo.child("feat/child", "feat/parent");
    let at = repo.worktree("feat/child");
    repo.commit("main", "later.txt", "later\n");
    let before = state(&repo, "feat/child", &at);
    crate::engine::git_writer::CRASH_AFTER_REFS.set(true);
    let after = repo.after(PostLandRestackMode::Auto, &FREE);
    assert!(after.note.is_some(), "{after:?}");
    assert_ne!(repo.tip("feat/child"), before.0, "the branch had moved");
    let staged = git_text(&at, &["diff", "--cached", "--name-status"]).unwrap();
    assert!(staged.contains("D\tlater.txt"), "{staged}");

    let found = records(repo.path()).unwrap().remove(0);
    assert!(found.interrupted, "{found:?}");
    // Work done in there since stays too.
    std::fs::write(at.join("notes.txt"), "since then\n").unwrap();
    let asked = RefCell::new(Vec::new());
    let checks = Checks {
        auto_resolve: false,
        gate: &|command| {
            asked.borrow_mut().push(form(command));
            Ok(())
        },
        worktree_free: &|_| Ok(()),
    };
    let undone = undo(repo.arg(), repo.path(), &found.id, &checks).unwrap();
    assert!(undone.undone, "{undone:?}");
    assert_eq!(asked.into_inner(), ["git update-ref --stdin"]);
    std::fs::remove_file(at.join("notes.txt")).expect("still there");
    assert_eq!(state(&repo, "feat/child", &at), before);
}

/// Git was killed while it wrote the files: the index is the old one, some files are
/// not. The undo used to move the branch and say nothing about them.
#[test]
fn undo_names_the_files_that_a_killed_restack_has_written() {
    let repo = Repo::new();
    repo.child("feat/child", "feat/parent");
    let at = repo.worktree("feat/child");
    repo.commit("main", "later.txt", "later\n");
    let before = state(&repo, "feat/child", &at);
    crate::engine::git_writer::CRASH_AFTER_REFS.set(true);
    let after = repo.after(PostLandRestackMode::Auto, &FREE);
    assert!(after.note.is_some(), "{after:?}");
    std::fs::write(at.join("later.txt"), "later\n").unwrap();
    std::fs::write(at.join("notes.txt"), "mine\n").unwrap();

    let id = records(repo.path()).unwrap().remove(0).id;
    let undone = undo(repo.arg(), repo.path(), &id, &FREE).unwrap();
    assert!(undone.undone, "{undone:?}");
    let left = undone.undo_left.join(" ");
    assert!(left.starts_with("'feat/child': "), "{left}");
    assert!(left.contains("later.txt"), "{left}");
    assert!(!left.contains("notes.txt"), "{left}");
    for (file, content) in [("later.txt", "later\n"), ("notes.txt", "mine\n")] {
        assert_eq!(std::fs::read_to_string(at.join(file)).unwrap(), content);
        std::fs::remove_file(at.join(file)).unwrap();
    }
    assert_eq!(state(&repo, "feat/child", &at), before);
}

/// The branch and its files are back, and only then the stack's record cannot be
/// written. That was reported as "not put back".
#[test]
fn an_undo_whose_record_cannot_be_written_is_still_an_undo() {
    let repo = Repo::new();
    repo.child("feat/child", "feat/parent");
    let at = repo.worktree("feat/child");
    let before = state(&repo, "feat/child", &at);
    let id = repo
        .after(PostLandRestackMode::Auto, &FREE)
        .record_id
        .unwrap();
    let stacks = repo.path().join(".git/gitpulse/stacks.json");
    let damaging = Checks {
        auto_resolve: false,
        gate: &|command| {
            if command.contains(&"update-ref") {
                std::fs::write(&stacks, "not json").unwrap();
            }
            Ok(())
        },
        worktree_free: &|_| Ok(()),
    };
    let undone = undo(repo.arg(), repo.path(), &id, &damaging).unwrap();
    assert_eq!(state(&repo, "feat/child", &at), before);
    assert!(undone.undone, "{undone:?}");
    let note = undone.steps[0].note.as_deref();
    assert_eq!(note, Some("put back where it was"));
    let left = undone.undo_left.join(" ");
    assert!(left.contains("could not be recorded"), "{left}");
}

/// The undo itself is cut short between the branch and its worktree. The branch is
/// where it was then, and all of the landed files are still there. The next undo
/// used to look at the branch alone and report success.
#[test]
fn an_undo_that_was_cut_short_is_finished_by_the_next_one() {
    let repo = Repo::new();
    repo.child("feat/child", "feat/parent");
    let at = repo.worktree("feat/child");
    repo.commit("main", "later.txt", "later\n");
    let before = state(&repo, "feat/child", &at);
    let id = repo
        .after(PostLandRestackMode::Auto, &FREE)
        .record_id
        .unwrap();

    crate::engine::git_writer::CRASH_AFTER_REFS.set(true);
    let crash = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        undo(repo.arg(), repo.path(), &id, &FREE)
    }));
    assert!(crash.is_err());
    assert_eq!(repo.tip("feat/child"), before.0, "the branch is back");
    assert!(at.join("later.txt").exists(), "its files are not");

    // Whatever is in the way, the branch stays where it was found. It used to go to
    // the restacked commit first, and to stay there.
    let cut_short = state(&repo, "feat/child", &at);
    let refused = |why: &str, checks: &Checks<'_>| {
        let record = undo(repo.arg(), repo.path(), &id, checks).unwrap();
        assert!(!record.undone, "{why}: {record:?}");
        let note = record.steps[0].note.as_deref().unwrap();
        assert!(note.contains("the files in its worktree are not"), "{note}");
        assert!(note.contains(why), "{note}");
        assert_eq!(repo.tip("feat/child"), before.0, "{why}");
    };
    let in_use = Checks {
        auto_resolve: false,
        gate: &|_| Ok(()),
        worktree_free: &|_| Err("an agent works in it".to_string()),
    };
    refused("an agent works in it", &in_use);
    const PUSHED: &str = "refs/remotes/origin/feat/child";
    repo.git(&["update-ref", PUSHED, &before.0]);
    refused("pushed since, to origin/feat/child", &FREE);
    repo.git(&["update-ref", "-d", PUSHED]);
    std::fs::write(at.join("later.txt"), "mine\n").unwrap();
    refused("not staged", &FREE);
    std::fs::write(at.join("later.txt"), "later\n").unwrap();
    assert_eq!(state(&repo, "feat/child", &at), cut_short);

    // With something of the person's staged as well, it is neither version. That
    // used to be reported as put back, with the landed files still staged.
    std::fs::write(at.join("own.txt"), "own\n").unwrap();
    git_text(&at, &["add", "own.txt"]).unwrap();
    refused("neither the old nor the restacked version", &FREE);
    git_text(&at, &["rm", "-q", "--cached", "own.txt"]).unwrap();
    std::fs::remove_file(at.join("own.txt")).unwrap();

    // The gate is asked about everything before the branch goes anywhere: it can take
    // long, and Waylode can be stopped meanwhile. A refusal changes nothing.
    let answer = |refuse: usize| {
        let asked = std::cell::Cell::new(0);
        let checks = Checks {
            auto_resolve: false,
            gate: &|_| {
                assert_eq!(repo.tip("feat/child"), before.0, "it has moved already");
                asked.set(asked.get() + 1);
                match asked.get() == refuse {
                    true => Err("not allowed here".to_string()),
                    false => Ok(()),
                }
            },
            worktree_free: &|_| Ok(()),
        };
        let undone = undo(repo.arg(), repo.path(), &id, &checks).unwrap();
        (undone.undone, asked.get())
    };
    // Forward, back again in reserve, and the full way back.
    let all = 2 + 6;
    for refuse in 1..=all {
        assert_eq!(answer(refuse), (false, refuse));
        assert_eq!(state(&repo, "feat/child", &at), cut_short, "{refuse}");
    }
    assert_eq!(answer(0), (true, all));
    assert_eq!(state(&repo, "feat/child", &at), before);
}

/// The same state without a crash: the checkout did not follow, and putting the
/// branch back failed too. The undo can still do it later.
#[cfg(unix)]
#[test]
fn undo_after_a_rollback_that_failed_moves_only_the_branch() {
    let repo = Repo::new();
    repo.child("feat/child", "feat/parent");
    let at = repo.worktree("feat/child");
    let before = state(&repo, "feat/child", &at);
    let stack = repo.land_parent();
    repo.commit("main", "later.txt", "later\n");
    let (_dir, path) = wrapped_git(
        r#"case " $* " in
*" read-tree "*) exit 128;;
*" update-ref --stdin"*) if [ -e "$here/moved" ]; then exit 1; fi; : > "$here/moved";;
esac"#,
    );
    let after = crate::engine::git_cli::with_test_git_path(&path, || {
        repo.after_with(PostLandRestackMode::Auto, Ok(stack), &FREE)
    });
    let (got, note) = status(&after, "feat/child");
    assert_eq!(got, RestackStatus::Failed, "{note}");
    assert!(note.contains("rollback was incomplete"), "{note}");
    assert_ne!(repo.tip("feat/child"), before.0, "the branch stayed moved");

    let id = after.record_id.expect("it can be undone");
    let undone = undo(repo.arg(), repo.path(), &id, &FREE).unwrap();
    assert!(undone.undone, "{undone:?}");
    assert_eq!(state(&repo, "feat/child", &at), before);
}

/// A branch that was locked or made the default one since is protected from the undo
/// as it is from the restack.
#[test]
fn undo_leaves_a_branch_that_was_locked_since() {
    let repo = Repo::new();
    let (one, two) = (
        repo.child("feat/one", "feat/parent"),
        repo.child("feat/two", "feat/one"),
    );
    let id = repo
        .after(PostLandRestackMode::Auto, &FREE)
        .record_id
        .unwrap();
    let restacked = repo.tip("feat/one");
    repo.git(&["config", "--add", "waylode.lockedBranch", "feat/one"]);
    let undone = undo(repo.arg(), repo.path(), &id, &FREE).unwrap();
    assert!(!undone.undone);
    let note = undone.steps[0].note.as_deref().unwrap();
    assert!(note.contains("not put back: it is locked"), "{note}");
    assert_eq!(repo.tip("feat/one"), restacked);
    assert_eq!(repo.tip("feat/two"), two);
    repo.git(&["config", "--unset-all", "waylode.lockedBranch"]);
    assert!(undo(repo.arg(), repo.path(), &id, &FREE).unwrap().undone);
    assert_eq!(repo.tip("feat/one"), one);
}

/// The snapshots share one pool with everything else that writes to the repository.
/// While a restack can be undone, its own is not among those that go.
#[test]
fn the_backup_of_a_restack_stays_as_long_as_it_can_be_undone() {
    let repo = Repo::new();
    repo.child("feat/child", "feat/parent");
    let id = repo
        .after(PostLandRestackMode::Auto, &FREE)
        .record_id
        .unwrap();
    let backup = records(repo.path()).unwrap().remove(0).snapshot_ref;
    let later = |label: &str| {
        let ask = OpAsk::default();
        GitWriter::record_op_snapshot(repo.arg(), label, None, None, &ask)
            .unwrap()
            .op_ref
    };
    let there = |op_ref: &str| !repo.git(&["for-each-ref", op_ref]).is_empty();
    let prune = |now: i64, most: usize| {
        GitWriter::prune_op_snapshots(repo.arg(), now, most, 60).unwrap();
    };
    let now = crate::ledger::ids::now_millis() as i64 / 1000;

    let (first, second) = (later("one"), later("two"));
    // Too many: the oldest of the others goes.
    prune(now, 1);
    assert_eq!((there(&backup), there(&first)), (true, false));
    // Too old: all the others go.
    prune(now + 3600, 1);
    assert_eq!((there(&backup), there(&second)), (true, false));

    // Where the records cannot be read, nothing says which one is still needed.
    let extra = later("three");
    let store = Store::open(repo.path()).unwrap();
    let conn = rusqlite::Connection::open(&store.db_path).unwrap();
    let record: String = conn
        .query_row(
            "SELECT payload_json FROM restacks WHERE record_id = ?1",
            rusqlite::params![&id],
            |row| row.get(0),
        )
        .unwrap();
    conn.execute(
        "UPDATE restacks SET payload_json = 'not json' WHERE record_id = ?1",
        rusqlite::params![&id],
    )
    .unwrap();
    GitWriter::prune_op_snapshots(repo.arg(), now + 3600, 1, 60).unwrap_err();
    assert!(there(&backup) && there(&extra));
    conn.execute(
        "UPDATE restacks SET payload_json = ?1 WHERE record_id = ?2",
        rusqlite::params![&record, &id],
    )
    .unwrap();
    drop(conn);

    assert!(undo(repo.arg(), repo.path(), &id, &FREE).unwrap().undone);
    prune(now + 3600, 1);
    assert!(!there(&backup), "nothing needs it any more");
}

/// The person has pushed the restacked branch. Putting it back would take the two
/// apart as much as the restack would have before.
#[test]
fn undo_leaves_a_branch_that_was_pushed_since() {
    let repo = Repo::new();
    repo.child("feat/child", "feat/parent");
    let after = repo.after(PostLandRestackMode::Auto, &FREE);
    let restacked = repo.tip("feat/child");
    repo.git(&["update-ref", "refs/remotes/origin/feat/child", &restacked]);
    let id = after.record_id.unwrap();
    let undone = undo(repo.arg(), repo.path(), &id, &FREE).unwrap();
    assert!(!undone.undone);
    let note = undone.steps[0].note.as_deref().unwrap();
    assert!(
        note.contains("pushed since, to origin/feat/child"),
        "{note}"
    );
    assert_eq!(repo.tip("feat/child"), restacked);
}

/// The branch gets a worktree while the gate is asked about moving it. That one
/// would be left behind with the old files.
#[test]
fn a_worktree_that_is_added_while_the_gate_is_asked_stops_the_move() {
    let repo = Repo::new();
    let tip = repo.child("feat/child", "feat/parent");
    let after = repo.after(
        PostLandRestackMode::Auto,
        &Checks {
            auto_resolve: false,
            gate: &|command| {
                if command.contains(&"update-ref") {
                    repo.worktree("feat/child");
                }
                Ok(())
            },
            worktree_free: &|_| Ok(()),
        },
    );
    let (got, note) = status(&after, "feat/child");
    assert_eq!(got, RestackStatus::Failed, "{note}");
    assert!(note.contains("checked out or released"), "{note}");
    assert_eq!(repo.tip("feat/child"), tip);
}

/// A branch that could not be placed may be one that is stacked on the landed one,
/// which then must not go.
#[test]
fn a_stack_that_was_not_read_to_the_end_keeps_the_landed_branch() {
    let repo = Repo::new();
    repo.child("feat/child", "feat/parent");
    let whole = crate::commands::stack_hierarchy_for_repo(repo.arg()).unwrap();
    assert_eq!(complete_stack(whole.clone()).unwrap(), whole.nodes);
    for (unresolved_branches, walk_incomplete) in [(2, false), (0, true)] {
        let partial = crate::stack::StackHierarchyPayload {
            unresolved_branches,
            walk_incomplete,
            ..whole.clone()
        };
        for mode in [PostLandRestackMode::Suggest, PostLandRestackMode::Auto] {
            let after = repo.after_with(mode, complete_stack(partial.clone()), &FREE);
            assert!(after.keep_landed.is_some(), "{mode:?}: {after:?}");
            assert!(after.note.unwrap().contains("could not be found out"));
        }
    }
}

/// The same through the command the app runs, with a stack that takes longer to
/// read than there is time for.
#[test]
fn a_batch_keeps_the_landed_branch_when_the_stack_was_not_read_to_the_end() {
    let landed = |deadline: Option<std::time::Duration>| {
        let repo = Repo::new();
        repo.child("feat/child", "feat/parent");
        // Nothing sits on this commit any more, so it has to be looked for.
        repo.commit("main", "later.txt", "later\n");
        let parent = repo.worktree("feat/parent");
        crate::test_support::trust_repo(&parent);
        let lane = crate::commands::WorktreeMergeBatchLane {
            worktree_path: Some(parent.to_str().unwrap().to_string()),
            branch: "feat/parent".to_string(),
            source_oid: Some(repo.tip("feat/parent")),
            squash: Some(true),
            commit_message: Some("land feat/parent".to_string()),
            hot_files: None,
            verify_in_scratch: Some(true),
        };
        crate::commands::STACK_DEADLINE.set(deadline);
        let landed = crate::commands::worktree_merge_batch_guarded_with_mode(
            &crate::workbench::WorkbenchState::default(),
            repo.arg(),
            Some("main"),
            &[lane],
            true,
            &|| Ok(PostLandRestackMode::Suggest),
            &|_, _| Ok(crate::commands::no_git_verdict()),
        );
        crate::commands::STACK_DEADLINE.set(None);
        landed.unwrap()
    };
    let whole = landed(None);
    assert!(whole.outcomes[0].branch_deleted, "{:?}", whole.outcomes);
    assert_eq!(whole.restack_steps.len(), 1);

    let partial = landed(Some(std::time::Duration::ZERO));
    let lane = &partial.outcomes[0];
    assert!(lane.ok && !lane.branch_deleted, "{lane:?}");
    let why = lane.branch_error.as_deref().unwrap();
    assert!(why.contains("could not be found out"), "{why}");
    assert!(partial.restack_note.is_some());
}

/// What the next start finds after a crash. It reports and changes nothing.
#[test]
fn an_interrupted_restack_is_reported_and_never_continued() {
    let repo = Repo::new();
    for (branch, from) in [
        ("feat/one", "feat/parent"),
        ("feat/two", "feat/one"),
        ("feat/three", "feat/two"),
    ] {
        repo.child(branch, from);
    }
    let steps = repo.plan();
    let mut record = RestackRecord::begin("main", "refs/gitpulse/ops/1".into(), &steps);
    let elsewhere = repo.tip("main");
    record.steps[0].status = RestackStatus::Restacked;
    record.steps[0].new_tip = Some(repo.tip("feat/one"));
    record.steps[1].status = RestackStatus::Rewriting;
    record.steps[1].new_tip = Some(elsewhere);
    let store = Store::open(repo.path()).unwrap();
    store.write(&record).unwrap();
    {
        let _running = Running::start(&record.id);
        assert!(
            !records(repo.path()).unwrap()[0].interrupted,
            "it is being worked on"
        );
        undo(repo.arg(), repo.path(), &record.id, &FREE).expect_err("still running");
    }
    // The process goes on after a panic, and nobody works on the restack any more.
    assert!(records(repo.path()).unwrap()[0].interrupted);

    let mut gone = std::process::Command::new("true").spawn_locked().unwrap();
    let pid = gone.id();
    gone.wait().unwrap();
    let crashed = Stored {
        record: record.clone(),
        pid,
        pid_start_ns: Some(1),
        pid_identity: None,
        stack_before: Vec::new(),
    };
    let conn = rusqlite::Connection::open(&store.db_path).unwrap();
    conn.execute(
        "UPDATE restacks SET payload_json = ?1 WHERE record_id = ?2",
        rusqlite::params![serde_json::to_string(&crashed).unwrap(), &record.id],
    )
    .unwrap();
    let tips: Vec<String> = steps.iter().map(|s| repo.tip(&s.branch)).collect();
    let found = records(repo.path()).unwrap().remove(0);
    assert!(found.interrupted);
    let told: Vec<_> = found.steps.iter().map(|s| s.status).collect();
    assert_eq!(
        told,
        [
            RestackStatus::Restacked,
            RestackStatus::Planned,
            RestackStatus::Planned
        ]
    );
    assert_eq!(
        steps
            .iter()
            .map(|s| repo.tip(&s.branch))
            .collect::<Vec<_>>(),
        tips
    );
    acknowledge(repo.path(), &record.id).unwrap();
    assert!(!records(repo.path()).unwrap()[0].interrupted);

    let repo_id = crate::portable_repo_id::ensure_for_common_dir(&store.common_git_dir).unwrap();
    conn.execute(
        "INSERT INTO restacks (repo_id, record_id, payload_json, created_at_ms) VALUES (?1, ?2, ?3, 0)",
        rusqlite::params![&repo_id, "0-broken", "{"],
    )
    .unwrap();
    drop(conn);
    records(repo.path()).expect_err("an unreadable record is not an empty list");
}

#[test]
fn a_record_id_is_one_file_name() {
    let repo = Repo::new();
    let child_tip = repo.child("feat/child", "feat/parent");
    let fork = repo.tip("feat/parent");
    let store = Store::open(repo.path()).unwrap();

    let other_dir = tempfile::tempdir().unwrap();
    let absolute = other_dir.path().join("beside");
    let absolute_str = absolute.to_string_lossy().into_owned();
    let overlong = "a".repeat(MAX_RECORD_ID_LEN + 1);
    let state_parent = store.db_path.parent().unwrap();
    std::fs::create_dir_all(state_parent).unwrap();
    let beside = state_parent.join("kept.json");
    std::fs::write(&beside, b"{}").unwrap();
    store.remove("../kept");
    assert!(beside.exists(), "Store::remove stays inside the store");
    std::fs::remove_file(&beside).unwrap();

    for bad_id in [
        "../../beside",
        "/tmp/beside",
        absolute_str.as_str(),
        "",
        "dir/child",
        "bad.id",
        overlong.as_str(),
    ] {
        let bad_record = RestackRecord {
            id: bad_id.to_string(),
            created_at_ms: 1,
            target_branch: "main".to_string(),
            snapshot_ref: "refs/gitpulse/ops/1".to_string(),
            finished: true,
            undone: false,
            by_hand: false,
            undo_held: false,
            undo_left: Vec::new(),
            stack_before: Vec::new(),
            interrupted: false,
            steps: vec![PostLandRestackStep {
                branch: "feat/child".to_string(),
                onto: "main".to_string(),
                fork_point: fork.clone(),
                old_tip: child_tip.clone(),
                new_tip: None,
                status: RestackStatus::Suggested,
                note: None,
                settled: Vec::new(),
            }],
        };
        store
            .write(&bad_record)
            .expect_err(&format!("Store::write must reject id '{bad_id}'"));
        store.remove(bad_id);
        acknowledge(repo.path(), bad_id)
            .expect_err(&format!("acknowledge must reject id '{bad_id}'"));
        undo(repo.arg(), repo.path(), bad_id, &FREE)
            .expect_err(&format!("undo must reject id '{bad_id}'"));
    }

    assert!(!state_parent.join("../../beside.json").exists());
    assert!(!other_dir.path().join("beside.json").exists());
}

#[test]
fn only_full_commit_ids_of_a_record_reach_git() {
    let repo = Repo::new();
    let old_tip = repo.child("feat/child", "feat/parent");
    let fork = repo.tip("feat/parent");
    let at = repo.worktree("feat/child");
    let at = at.to_str().unwrap();

    for (commit, between) in [
        (old_tip.as_str(), (old_tip.as_str(), "HEAD")),
        (old_tip.as_str(), ("HEAD", old_tip.as_str())),
        ("HEAD", (old_tip.as_str(), old_tip.as_str())),
    ] {
        shows(at, commit, between).expect_err("a name is not a commit id");
    }
    staged_is(at, "HEAD").expect_err("a name is not a commit id");

    // Nor is a record in the store read when one of its commits is not.
    let store = Store::open(repo.path()).unwrap();
    let stored = Stored {
        record: RestackRecord {
            id: "1700000000000-1".to_string(),
            created_at_ms: 1_700_000_000_000,
            target_branch: "main".to_string(),
            snapshot_ref: "refs/gitpulse/ops/1".to_string(),
            finished: true,
            undone: false,
            by_hand: false,
            undo_held: false,
            undo_left: Vec::new(),
            stack_before: Vec::new(),
            interrupted: false,
            steps: vec![PostLandRestackStep {
                branch: "feat/child".to_string(),
                onto: "main".to_string(),
                fork_point: fork,
                old_tip,
                new_tip: Some("HEAD".to_string()),
                status: RestackStatus::Restacked,
                note: None,
                settled: Vec::new(),
            }],
        },
        stack_before: Vec::new(),
        pid: std::process::id(),
        pid_start_ns: None,
        pid_identity: None,
    };
    let repo_id = crate::portable_repo_id::ensure_for_common_dir(&store.common_git_dir).unwrap();
    let conn = crate::repo_records_store::open_db(&store.db_path).unwrap();
    crate::repo_records_store::put_restack(
        &conn,
        &repo_id,
        &stored.record.id,
        &serde_json::to_string(&stored).unwrap(),
        stored.record.created_at_ms,
    )
    .unwrap();
    drop(conn);
    let error = undo(repo.arg(), repo.path(), &stored.record.id, &FREE)
        .expect_err("undo must not use the record");
    assert!(
        error.message().contains("cannot read"),
        "{}",
        error.message()
    );
}

#[test]
fn a_record_with_a_bad_field_is_neither_written_nor_read() {
    let repo = Repo::new();
    let old_tip = repo.child("feat/child", "feat/parent");
    let fork = repo.tip("feat/parent");
    let store = Store::open(repo.path()).unwrap();
    let scratch_dir = tempfile::tempdir().unwrap();

    let valid = RestackRecord {
        id: "1700000000000-7".to_string(),
        created_at_ms: 1_700_000_000_000,
        target_branch: "main".to_string(),
        snapshot_ref: "refs/gitpulse/ops/7".to_string(),
        finished: true,
        undone: false,
        by_hand: true,
        undo_held: false,
        undo_left: Vec::new(),
        stack_before: vec![StackBefore {
            branch: "feat/child".to_string(),
            parent: "feat/parent".to_string(),
            base: Some(fork.clone()),
            one_of_several: false,
        }],
        interrupted: false,
        steps: vec![PostLandRestackStep {
            branch: "feat/child".to_string(),
            onto: "main".to_string(),
            fork_point: fork.clone(),
            old_tip: old_tip.clone(),
            new_tip: Some(old_tip.clone()),
            status: RestackStatus::Restacked,
            note: None,
            settled: Vec::new(),
        }],
    };
    store.write(&valid).expect("valid record must write");
    assert_eq!(store.read_all().unwrap().len(), 1);

    // Mismatched file stem on disk must be rejected by read_record.
    let valid_stored = Stored {
        record: valid.clone(),
        stack_before: valid.stack_before.clone(),
        pid: std::process::id(),
        pid_start_ns: None,
        pid_identity: None,
    };
    let wrong_stem = scratch_dir.path().join("1700000000000-999.json");
    std::fs::write(&wrong_stem, serde_json::to_vec(&valid_stored).unwrap()).unwrap();
    read_record(&wrong_stem).expect_err("read_record must reject file stem mismatch");
    std::fs::remove_file(&wrong_stem).unwrap();

    // Mutate each validated field into an invalid value and assert both Store::write and read_record reject it.
    let cases: Vec<(&str, RestackRecord)> = vec![
        ("bad target_branch", {
            let mut r = valid.clone();
            r.target_branch = "-main".to_string();
            r
        }),
        ("bad snapshot_ref prefix", {
            let mut r = valid.clone();
            r.snapshot_ref = "refs/heads/main".to_string();
            r
        }),
        ("bad step.branch", {
            let mut r = valid.clone();
            r.steps[0].branch = "refs/heads/feat/child".to_string();
            r
        }),
        ("bad step.onto", {
            let mut r = valid.clone();
            r.steps[0].onto = "../main".to_string();
            r
        }),
        ("short step.fork_point", {
            let mut r = valid.clone();
            r.steps[0].fork_point = "abcdef12".to_string();
            r
        }),
        ("short step.old_tip", {
            let mut r = valid.clone();
            r.steps[0].old_tip = "HEAD".to_string();
            r
        }),
        ("short step.new_tip", {
            let mut r = valid.clone();
            r.steps[0].new_tip = Some("deadbeef".to_string());
            r
        }),
        ("bad stack_before.branch", {
            let mut r = valid.clone();
            r.stack_before[0].branch = "-name".to_string();
            r
        }),
        ("bad stack_before.parent", {
            let mut r = valid.clone();
            r.stack_before[0].parent = "refs/gitpulse/ops/1".to_string();
            r
        }),
        ("short stack_before.base", {
            let mut r = valid.clone();
            r.stack_before[0].base = Some("1234567".to_string());
            r
        }),
    ];

    for (label, bad) in cases {
        store
            .write(&bad)
            .expect_err(&format!("Store::write must reject {label}"));
        let raw_path = scratch_dir.path().join(format!("{}.json", bad.id));
        let stored = Stored {
            record: bad.clone(),
            stack_before: bad.stack_before.clone(),
            pid: std::process::id(),
            pid_start_ns: None,
            pid_identity: None,
        };
        std::fs::write(&raw_path, serde_json::to_vec(&stored).unwrap()).unwrap();
        read_record(&raw_path).expect_err(&format!("read_record must reject {label}"));
    }
}

/// Versions before the state folder kept the records in the repository, where an agent can
/// write one too. The person still learns of a restack that was cut short, and nothing is
/// done on what the record says.
#[test]
fn an_unfinished_record_of_an_earlier_version_is_shown_and_never_acted_on() {
    let repo = Repo::new();
    let child_tip = repo.child("feat/child", "feat/parent");
    let old = repo.path().join(".git/gitpulse/restacks");
    std::fs::create_dir_all(&old).unwrap();
    let mut record = RestackRecord::begin("main", "refs/gitpulse/ops/1".into(), &repo.plan());
    record.steps[0].status = RestackStatus::Rewriting;
    // What an undo would move the branch away from, if it believed the record.
    record.steps[0].new_tip = Some(child_tip.clone());
    record.steps[0].old_tip = repo.tip("main");
    let mut gone = std::process::Command::new("true").spawn_locked().unwrap();
    let pid = gone.id();
    gone.wait().unwrap();
    let plant = |record: &RestackRecord| {
        let stored = Stored {
            record: record.clone(),
            stack_before: Vec::new(),
            pid,
            pid_start_ns: Some(1),
            pid_identity: None,
        };
        let path = old.join(format!("{}.json", record.id));
        std::fs::write(&path, serde_json::to_vec(&stored).unwrap()).unwrap();
        path
    };
    let file = plant(&record);
    let written = std::fs::read(&file).unwrap();
    // Neither a broken one, nor a finished one, nor one with an option for a commit id.
    std::fs::write(old.join("0-corrupt.json"), b"{").unwrap();
    let mut other = record.clone();
    other.id = "1-1".to_string();
    other.finished = true;
    plant(&other);
    other.id = "2-1".to_string();
    other.finished = false;
    other.steps[0].new_tip = Some("--output=/tmp/should-never-exist".to_string());
    plant(&other);

    let shown = records(repo.path()).unwrap();
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert!(shown[0].interrupted && shown[0].id == record.id);
    assert_eq!(shown[0].steps[0].new_tip, None, "nothing to undo");
    let note = shown[0].steps[0].note.as_deref().unwrap();
    assert!(note.contains(&record.steps[0].old_tip[..12]), "{note}");
    let needed = needed_snapshots(repo.path()).unwrap();
    assert!(needed.contains("refs/gitpulse/ops/1"), "{needed:?}");

    let error = undo(repo.arg(), repo.path(), &record.id, &FREE).unwrap_err();
    assert!(error.message().contains("earlier version"), "{error:?}");
    assert_eq!(repo.tip("feat/child"), child_tip);
    for id in ["1-1", "2-1"] {
        acknowledge(repo.path(), id).expect_err("not shown, so not acknowledged");
    }

    // "Keep as it is" puts it aside, and the old file stays as it was.
    acknowledge(repo.path(), &record.id).unwrap();
    let after = records(repo.path()).unwrap();
    assert!(after.len() == 1 && after[0].finished && !after[0].interrupted);
    assert_eq!(std::fs::read(&file).unwrap(), written);
    assert!(needed_snapshots(repo.path()).unwrap().is_empty());
}

#[test]
fn a_restack_is_recorded_in_the_state_folder_and_not_in_the_repository() {
    let repo = Repo::new();
    repo.child("feat/child", "feat/parent");
    let after = repo.after(PostLandRestackMode::Auto, &FREE);
    let id = after.record_id.expect("restack record id");
    assert!(!repo.path().join(".git/gitpulse/restacks").exists());
    let store = Store::open(repo.path()).unwrap();
    let state_dir = crate::path_layout::state_dir().unwrap();
    assert_eq!(
        store.db_path,
        state_dir.join(crate::repo_records_store::REPO_RECORDS_DB_FILE)
    );
    assert!(store.db_path.is_file());
    assert!(store.has_record_in_store(&id));
}

#[test]
fn linked_worktree_shares_host_state_dir_restack_store() {
    let repo = Repo::new();
    let before = repo.child("feat/child", "feat/parent");
    repo.child("feat/other", "main");
    let wt = repo.worktree("feat/other");
    crate::test_support::trust_repo(&wt);

    let main_store = Store::open(repo.path()).unwrap();
    let wt_store = Store::open(&wt).unwrap();
    assert_eq!(
        main_store.db_path, wt_store.db_path,
        "linked worktree and main checkout must resolve the same host-only restack store"
    );
    assert_eq!(
        main_store.common_git_dir, wt_store.common_git_dir,
        "linked worktree and main checkout must share one common git directory"
    );

    let after = repo.after(PostLandRestackMode::Auto, &FREE);
    let id = after.record_id.expect("restack record id");
    let wt_records = records(&wt).unwrap();
    assert_eq!(wt_records.len(), 1);
    assert_eq!(wt_records[0].id, id);

    let undone = undo(wt.to_str().unwrap(), &wt, &id, &FREE).unwrap();
    assert!(undone.undone);
    assert_eq!(repo.tip("feat/child"), before);
}

#[test]
fn store_open_fails_closed_when_state_dir_is_unavailable() {
    let serial = crate::test_support::env::env_serial();
    let repo = Repo::new();
    let _env = crate::test_support::env::bind_env(&serial)
        .remove(crate::path_layout::WAYLODE_HOME_ENV)
        .set(crate::path_layout::WAYLODE_STATE_DIR_ENV, "relative/state");

    assert_eq!(crate::path_layout::state_dir(), None);
    let err = Store::open(repo.path())
        .err()
        .expect("Store::open must fail closed when state_dir() is None");
    assert!(
        err.message().contains("state directory"),
        "unexpected error: {}",
        err.message()
    );
    assert!(
        !repo.path().join(".git/gitpulse/restacks").exists(),
        "must never fall back to .git/gitpulse/restacks"
    );
}
