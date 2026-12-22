// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::super::post_land_restack::tests::Repo;
use super::*;

/// Stops a rebase of `branch` in the checkout `at` in the middle of its work.
pub(in crate::engine) fn stop_rebase(at: &Path, backend: &[&str]) {
    let mut args = vec!["rebase"];
    args.extend(backend);
    args.push("main");
    git_text(at, &args).expect_err("the rebase conflicts");
}

/// `feat/child` on `feat/parent`, whose rebase onto `main` conflicts.
pub(in crate::engine) fn conflicting() -> Repo {
    let repo = Repo::new();
    repo.child("feat/child", "feat/parent");
    repo.commit("feat/child", "base.txt", "theirs\n");
    repo.commit("main", "base.txt", "ours\n");
    repo
}

/// Whether Git itself lets the branch be moved: the measure for this check.
fn git_moves(repo: &Repo, branch: &str) -> bool {
    let tip = repo.tip(branch);
    let run = git_captured(repo.path(), &["branch", "-f", branch, &tip]).unwrap();
    run.success
}

#[test]
fn a_branch_that_a_rebase_or_bisect_has_taken_over_is_found_where_git_finds_it() {
    type Start = fn(&Path);
    let ways: [(&str, Start); 4] = [
        ("rebase", |at| stop_rebase(at, &["--merge"])),
        ("rebase", |at| stop_rebase(at, &["--apply"])),
        ("rebase", |at| stop_rebase(at, &["--update-refs"])),
        ("bisect", |at| {
            git_text(at, &["bisect", "start", "HEAD", "HEAD~2"]).unwrap();
        }),
    ];
    for (index, (what, start)) in ways.into_iter().enumerate() {
        for linked in [false, true] {
            let repo = conflicting();
            let at = if linked {
                repo.worktree("feat/child")
            } else {
                repo.git(&["checkout", "-q", "feat/child"]);
                repo.path().to_path_buf()
            };
            assert!(operation_on(repo.path(), "feat/child").unwrap().is_none());
            start(&at);
            let case = format!("{what} {index}, linked: {linked}");
            let listed = crate::engine::worktree::read_worktree_entries(repo.path()).unwrap();
            assert!(
                !listed
                    .iter()
                    .any(|e| e.branch.as_deref() == Some("feat/child")),
                "{case}: Git lists it as checked out nowhere"
            );
            let busy = branches_in_an_operation(repo.path()).unwrap();
            for branch in ["feat/child", "feat/parent"] {
                assert_eq!(
                    busy.contains_key(branch),
                    !git_moves(&repo, branch),
                    "{case}: {branch}"
                );
            }
            let why = &busy["feat/child"];
            assert!(why.contains(what), "{case}: {why}");
            let place = if linked {
                "feat-child"
            } else {
                "main checkout"
            };
            assert!(why.contains(place), "{case}: {why}");
        }
    }
}

/// A rebase with `--update-refs` moves the branches below as well.
#[test]
fn the_branches_a_rebase_will_update_are_busy_too() {
    let repo = conflicting();
    let at = repo.worktree("feat/child");
    stop_rebase(&at, &["--update-refs"]);
    assert!(!git_moves(&repo, "feat/parent"));
    let why = operation_on(repo.path(), "feat/parent").unwrap();
    assert!(why.is_some_and(|why| why.contains("rebase")));
}

/// The remote, with `feat/child` pushed to it in one of several ways.
fn with_remote(repo: &Repo) -> tempfile::TempDir {
    let remote = tempfile::tempdir().unwrap();
    crate::engine::git_cli::git_global(&[
        "init",
        "-q",
        "--bare",
        "-b",
        "main",
        remote.path().to_str().unwrap(),
    ])
    .unwrap();
    repo.git(&["remote", "add", "origin", remote.path().to_str().unwrap()]);
    repo.git(&["push", "-q", "origin", "main"]);
    remote
}

#[test]
fn a_real_push_is_found_in_a_single_branch_clone_and_after_an_amend() {
    let pushed = |repo: &Repo| {
        published(
            repo.path(),
            "feat/child",
            "main",
            &repo.tip("feat/parent"),
            &repo.tip("feat/child"),
        )
        .unwrap()
    };
    let amend = |repo: &Repo| {
        repo.git(&["checkout", "-q", "feat/child"]);
        repo.git(&["commit", "-q", "--amend", "-m", "said better"]);
        repo.git(&["checkout", "-q", "main"]);
    };

    // The clone follows `main` only: no remote-tracking branch, just the upstream.
    let repo = conflicting();
    let _remote = with_remote(&repo);
    repo.git(&[
        "config",
        "remote.origin.fetch",
        "+refs/heads/main:refs/remotes/origin/main",
    ]);
    assert_eq!(pushed(&repo), None);
    repo.git(&["push", "-q", "-u", "origin", "feat/child"]);
    let refs = repo.git(&["for-each-ref", "--format=%(refname)", "refs/remotes"]);
    assert!(!refs.contains("feat/child"), "{refs}");
    assert!(pushed(&repo).unwrap().contains("origin/feat/child"));

    // Pushed without an upstream, then amended: no commit of it is on the remote.
    let repo = conflicting();
    let _remote = with_remote(&repo);
    repo.git(&["push", "-q", "origin", "feat/child"]);
    amend(&repo);
    assert!(pushed(&repo).unwrap().contains("origin/feat/child"));

    // Under another name.
    let repo = conflicting();
    let _remote = with_remote(&repo);
    repo.git(&["push", "-q", "-u", "origin", "feat/child:theirs"]);
    amend(&repo);
    assert!(pushed(&repo).unwrap().contains("origin/theirs"));
}

/// `git worktree add -b x <path> origin/main` sets the upstream to `origin/main`.
#[test]
fn following_the_default_branch_or_the_target_is_not_a_push() {
    let repo = conflicting();
    let _remote = with_remote(&repo);
    repo.git(&["fetch", "-q", "origin"]);
    let at = repo.path().join("wts/fresh");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "fresh",
        at.to_str().unwrap(),
        "origin/main",
    ]);
    assert_eq!(
        repo.git(&["config", "branch.fresh.merge"]),
        "refs/heads/main"
    );
    assert_eq!(pushed_as(repo.path(), "fresh", "main").unwrap(), None);
    assert_eq!(
        pushed_as(repo.path(), "fresh", "feat/parent").unwrap(),
        None
    );

    // A local branch as upstream is no remote.
    repo.git(&["branch", "-q", "--track", "local", "feat/parent"]);
    assert_eq!(pushed_as(repo.path(), "local", "main").unwrap(), None);

    // Neither the target nor, as far as anybody can tell, the default branch.
    repo.git(&["config", "branch.fresh.merge", "refs/heads/release"]);
    let at = pushed_as(repo.path(), "fresh", "main").unwrap();
    assert_eq!(at.as_deref(), Some("origin/release"));
}

#[test]
fn signed_commits_are_counted_from_the_commits_and_long_lists_say_how_long() {
    let repo = conflicting();
    let (base, tip) = (repo.tip("feat/parent"), repo.tip("feat/child"));
    assert_eq!(signed_commits(repo.path(), &base, &tip).unwrap(), 0);
    let signed = sign(&repo, "feat/child");
    assert_eq!(signed_commits(repo.path(), &base, &signed).unwrap(), 1);

    for n in 0..NAMED_COMMITS {
        repo.commit("feat/child", "more.txt", &format!("{n}\n"));
    }
    let range = format!("{base}..{}", repo.tip("feat/child"));
    let (count, named) = name_commits(repo.path(), &[&range]).unwrap().unwrap();
    assert_eq!(count, NAMED_COMMITS + 2);
    assert!(named.ends_with("and 2 more"), "{named}");
    assert_eq!(name_commits(repo.path(), &["main..main"]).unwrap(), None);
}

/// Gives the last commit of `branch` a signature nobody has to be able to check.
pub(in crate::engine) fn sign(repo: &Repo, branch: &str) -> String {
    let raw = repo.git(&["cat-file", "commit", branch]);
    let (header, message) = raw.split_once("\n\n").unwrap();
    let signature = "gpgsig -----BEGIN PGP SIGNATURE-----\n \n AAAA\n -----END PGP SIGNATURE-----";
    let file = repo.path().join(".git/signed-commit");
    std::fs::write(&file, format!("{header}\n{signature}\n\n{message}\n")).unwrap();
    let signed = repo.git(&["hash-object", "-t", "commit", "-w", file.to_str().unwrap()]);
    repo.git(&["update-ref", &format!("refs/heads/{branch}"), &signed]);
    signed
}
