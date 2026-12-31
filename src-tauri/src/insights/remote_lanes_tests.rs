// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! CLOUD-7: what another clone pushed is compared as a lane, each exclusion
//! holds, and what is left out or unknown is said.

use super::*;
use crate::engine::git_cli::git_text;
use crate::insights::merge_conflicts::merge_conflicts;
use crate::test_support::{git_in, repo_with_worktrees, write};
use std::path::PathBuf;
use tempfile::TempDir;

fn commit_file(dir: &Path, file: &str, content: &str) {
    write(dir, file, content);
    git_in(dir, &["add", "-A"]);
    git_in(dir, &["commit", "-q", "-m", file]);
}

/// A repository with an `origin` that is never contacted.
fn fixture(linked: usize) -> (TempDir, TempDir, Vec<PathBuf>, PathBuf) {
    let (main, parent, linked) = repo_with_worktrees(linked);
    let root = main.path().canonicalize().unwrap();
    git_in(&root, &["remote", "add", "origin", "/nowhere"]);
    (main, parent, linked, root)
}

/// Makes `refs/remotes/origin/<branch>` a commit of its own on `main` that
/// writes `content` to `file`, as a fetch of another clone's push would.
fn pushed(root: &Path, branch: &str, file: &str, content: &str) {
    git_in(root, &["switch", "-q", "--detach", "main"]);
    commit_file(root, file, content);
    let name = format!("refs/remotes/origin/{branch}");
    git_in(root, &["update-ref", &name, "HEAD"]);
    git_in(root, &["switch", "-q", "main"]);
}

fn names(found: &RemoteBranches) -> Vec<&str> {
    found.items.iter().map(|b| b.ref_name.as_str()).collect()
}

#[test]
fn a_branch_another_clone_pushed_is_compared_with_the_checkouts_here() {
    let (_main, _parent, linked, root) = fixture(1);
    commit_file(&linked[0], "seed.txt", "from the lane here");
    pushed(&root, "claude/far", "seed.txt", "from another host");

    let read = merge_conflicts(root.to_str().unwrap());

    assert!(read.ok, "{read:?}");
    assert_eq!(read.conflict, 1, "{read:?}");
    assert_eq!(read.items[0].b_path, "refs/remotes/origin/claude/far");
    let remote = read.remote_branches.expect("reported");
    assert!(remote.ok, "{remote:?}");
    assert_eq!(names(&remote), ["refs/remotes/origin/claude/far"]);
    assert_eq!((remote.left_out_old, remote.left_out_cap), (0, 0));
    assert_eq!(
        remote.last_fetch_age_ms, None,
        "nothing was ever fetched here, and that is not age zero"
    );
}

#[test]
fn a_ref_another_lane_already_stands_for_is_not_a_second_lane() {
    let (_main, _parent, linked, root) = fixture(2);
    // The default branch, ahead of the local one and with no origin/HEAD.
    pushed(&root, "main", "ahead.txt", "x");
    // A remote HEAD pointer, and a branch the default already contains.
    git_in(
        &root,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    git_in(&root, &["update-ref", "refs/remotes/origin/merged", "main"]);
    // The upstream of a checked-out branch, which has moved past it.
    pushed(&root, "tracked", "tracked.txt", "x");
    let config = |key: &str, value: &str| git_in(&root, &["config", key, value]);
    config("branch.agent/00.remote", "origin");
    config("branch.agent/00.merge", "refs/heads/tracked");
    config("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*");
    // A push without an upstream: the checkout has gone on from it.
    commit_file(&linked[1], "one.txt", "1");
    git_in(
        &linked[1],
        &["update-ref", "refs/remotes/origin/pushed", "HEAD"],
    );
    commit_file(&linked[1], "two.txt", "2");
    // A fetched pull request keeps its own lane.
    pushed(&root, "pr-7", "pr.txt", "x");
    git_in(
        &root,
        &[
            "update-ref",
            "refs/waylode/pr/7/head",
            "refs/remotes/origin/pr-7",
        ],
    );
    pushed(&root, "other", "other.txt", "x");

    let read = merge_conflicts(root.to_str().unwrap());

    let remote = read.remote_branches.expect("reported");
    assert!(remote.ok, "{remote:?}");
    assert_eq!(names(&remote), ["refs/remotes/origin/other"]);
    assert_eq!(remote.total, 1);
}

/// `git push` without `-u` records no upstream, and an amend leaves what was
/// pushed outside the checkout's history: it is still this clone's own branch.
#[test]
fn a_branch_pushed_from_here_and_then_amended_is_no_other_clones_work() {
    let (_main, _parent, linked, root) = fixture(1);
    commit_file(&linked[0], "seed.txt", "first try");
    git_in(
        &linked[0],
        &["update-ref", "refs/remotes/origin/agent/00", "HEAD"],
    );
    write(&linked[0], "seed.txt", "second try");
    git_in(
        &linked[0],
        &["commit", "-q", "-a", "--amend", "-m", "again"],
    );
    pushed(&root, "other", "other.txt", "x");

    let read = merge_conflicts(root.to_str().unwrap());

    assert_eq!(read.conflict, 0, "{read:?}");
    let remote = read.remote_branches.expect("reported");
    assert!(remote.ok, "{remote:?}");
    assert_eq!(names(&remote), ["refs/remotes/origin/other"]);
}

/// A checkout with no commit yet, and a remote `HEAD` whose branch is gone, are
/// no commits: git refuses a question that names one.
#[test]
fn a_head_that_is_no_commit_costs_no_other_lane_its_exclusion() {
    let (_main, _parent, linked, root) = fixture(1);
    commit_file(&linked[0], "one.txt", "1");
    git_in(
        &linked[0],
        &["update-ref", "refs/remotes/origin/pushed", "HEAD"],
    );
    commit_file(&linked[0], "two.txt", "2");
    pushed(&root, "other", "other.txt", "x");
    git_in(
        &root,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/gone",
        ],
    );
    let head = git_text(&linked[0], &["rev-parse", "HEAD"]).unwrap();
    let (none, missing) = ("0".repeat(40), "9".repeat(40));
    let lanes: Vec<Lane<'_>> = [head.trim(), &none, &missing]
        .into_iter()
        .map(|head| Lane { head, branch: None })
        .collect();

    let found = remote_branches(&root, &lanes, 8, READ_BUDGET);

    assert!(found.ok, "{found:?}");
    assert_eq!(names(&found), ["refs/remotes/origin/other"]);
}

#[test]
fn a_character_nobody_sees_is_written_out_in_a_name() {
    let (_main, _parent, _linked, root) = fixture(0);
    pushed(&root, "fix\u{200b}ed", "a.txt", "x");
    let found = remote_branches(&root, &[], 8, READ_BUDGET);
    assert_eq!(names(&found), ["refs/remotes/origin/fix\\u{200b}ed"]);
}

#[test]
fn a_look_that_has_no_time_left_says_so() {
    let (_main, _parent, _linked, root) = fixture(0);
    pushed(&root, "other", "other.txt", "x");
    let found = remote_branches(&root, &[], 8, Duration::ZERO);
    assert!(!found.ok, "{found:?}");
    assert!(found.error.contains("not read in time"), "{found:?}");
    assert!(found.items.is_empty());
}

#[test]
fn an_old_branch_and_one_past_the_room_are_counted_not_dropped() {
    let (_main, _parent, _linked, root) = fixture(0);
    for n in 0..3 {
        pushed(&root, &format!("new-{n}"), &format!("{n}.txt"), "x");
    }
    git_in(&root, &["switch", "-q", "--detach", "main"]);
    write(&root, "old.txt", "x");
    git_in(&root, &["add", "-A"]);
    // git takes the committer date from the environment only, or from an
    // amend that copies the author's.
    git_in(
        &root,
        &["commit", "-q", "-m", "old", "--date=2001-02-03T04:05:06Z"],
    );
    git_in(
        &root,
        &[
            "rebase",
            "-q",
            "--committer-date-is-author-date",
            "--force-rebase",
            "HEAD~1",
        ],
    );
    git_in(&root, &["update-ref", "refs/remotes/origin/old", "HEAD"]);
    git_in(&root, &["switch", "-q", "main"]);

    let found = remote_branches(&root, &[], 2, READ_BUDGET);

    assert!(found.ok, "{found:?}");
    assert_eq!(found.items.len(), 2, "{found:?}");
    assert_eq!(
        (found.total, found.left_out_old, found.left_out_cap),
        (4, 1, 1),
        "{found:?}"
    );
}

/// A pushed branch must not be why two checkouts here go unanswered.
#[test]
fn remote_lanes_never_take_a_pair_from_the_checkouts() {
    let (_main, _parent, linked, root) = fixture(2);
    for (n, lane) in linked.iter().enumerate() {
        commit_file(lane, "seed.txt", &format!("lane {n}"));
    }
    for n in 0..4 {
        pushed(&root, &format!("far-{n}"), "seed.txt", &format!("far {n}"));
    }

    // Three checkouts make three pairs, a fourth lane six.
    let within = |pairs| {
        crate::insights::merge_conflicts::merge_conflicts_within(
            root.to_str().unwrap(),
            pairs,
            std::time::Duration::from_secs(120),
        )
    };
    let tight = within(5);
    assert!(tight.ok, "{tight:?}");
    assert_eq!(tight.worktrees, 3);
    let remote = tight.remote_branches.unwrap();
    assert_eq!((remote.items.len(), remote.left_out_cap), (0, 4));

    let one_more = within(6);
    assert!(one_more.ok, "{one_more:?}");
    assert_eq!(one_more.remote_branches.unwrap().items.len(), 1);
}

#[test]
fn the_age_of_the_last_fetch_is_the_newest_of_any_worktree() {
    let (_main, _parent, linked, root) = fixture(1);
    std::fs::write(root.join(".git/FETCH_HEAD"), "").unwrap();
    let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(root.join(".git/FETCH_HEAD"))
        .unwrap()
        .set_modified(hour_ago)
        .unwrap();
    let old = remote_branches(&root, &[], 8, READ_BUDGET)
        .last_fetch_age_ms
        .unwrap();
    assert!((3_600_000..3_700_000).contains(&old), "{old}");

    let private = git_text(&linked[0], &["rev-parse", "--git-path", "FETCH_HEAD"]).unwrap();
    std::fs::write(linked[0].join(private.trim()), "").unwrap();
    let recent = remote_branches(&root, &[], 8, READ_BUDGET)
        .last_fetch_age_ms
        .unwrap();
    assert!(recent < 600_000, "{recent}");
}

#[test]
fn refs_that_cannot_be_read_are_a_failed_read_not_an_empty_one() {
    let dir = tempfile::tempdir().unwrap();
    let found = remote_branches(dir.path(), &[], 8, READ_BUDGET);
    assert!(!found.ok);
    assert!(!found.error.is_empty());
}

/// Reading what other clones pushed comes before the first merge, so its time has to be given
/// back: two checkouts here are answered for as if nobody had pushed anything.
#[test]
fn reading_the_remote_lanes_takes_no_time_from_the_checkouts() {
    let (_main, _parent, linked, root) = fixture(2);
    for (n, lane) in linked.iter().enumerate() {
        commit_file(lane, "seed.txt", &format!("lane {n}"));
    }
    pushed(&root, "far", "seed.txt", "from another host");
    let budget = std::time::Duration::from_secs(20);
    let read = crate::insights::merge_conflicts::while_reading_elsewhere_takes(budget, || {
        crate::insights::merge_conflicts::merge_conflicts_within(
            root.to_str().unwrap(),
            100,
            budget,
        )
    });
    let here: Vec<_> = read
        .items
        .iter()
        .filter(|p| !p.b_path.starts_with("refs/remotes/"))
        .collect();
    assert_eq!(here.len(), 1, "{read:?}");
    assert!(
        matches!(
            here[0].verdict,
            crate::engine::object_quarantine::MergeCandidate::Conflict { .. }
        ),
        "{read:?}"
    );
    assert!(read.not_tried > 0, "the pushed branch waits: {read:?}");
}
