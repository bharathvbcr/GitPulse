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
    let told = published(
        repo.path(),
        "feat/child",
        "main",
        &repo.tip("feat/parent"),
        &repo.tip("feat/child"),
    )
    .expect_err("a push without -u would leave no trace here");
    assert!(told.message().contains("cannot be told"), "{told:?}");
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

/// A push leaves its trace where the remote's `fetch` settings say, which need not be
/// `refs/remotes`. Where they name no place for the branch, that is an answer that is
/// missing, and not a "no".
#[test]
fn a_push_is_looked_for_where_the_fetch_settings_put_it() {
    let asked = |repo: &Repo| {
        let base = repo.tip("feat/parent");
        pushed_as(repo.path(), "feat/child", "main", &base)
    };
    const ALL: &str = "+refs/heads/*:refs/remotes/origin/*";
    // The settings, whether they are an answer before the push, and where it is found.
    let cases: [(&[&str], bool, Option<&str>); 7] = [
        (&[ALL], true, Some("origin/feat/child")),
        (
            &["+refs/heads/*:refs/up/origin/*"],
            true,
            Some("refs/up/origin/feat/child"),
        ),
        (
            &[
                "+refs/heads/main:refs/remotes/origin/main",
                "refs/heads/feat/*:refs/remotes/feats/*",
            ],
            true,
            Some("feats/child"),
        ),
        (&["+refs/heads/main:refs/remotes/origin/main"], false, None),
        // A push still writes the ref, but one from elsewhere is never fetched.
        (
            &[ALL, "^refs/heads/feat/*"],
            false,
            Some("origin/feat/child"),
        ),
        // As in a mirror: what it writes cannot be told from a branch made here.
        (&["+refs/*:refs/*"], false, None),
        (&[], false, None),
    ];
    for (settings, clear, found) in cases {
        let repo = conflicting();
        let _remote = with_remote(&repo);
        repo.git(&["config", "--unset-all", "remote.origin.fetch"]);
        for setting in settings {
            repo.git(&["config", "--add", "remote.origin.fetch", setting]);
        }
        let case = format!("{settings:?}");
        if clear {
            assert_eq!(asked(&repo).unwrap(), None, "{case}");
        } else {
            let told = asked(&repo).expect_err(&case);
            for part in [
                "'feat/child' was pushed to 'origin'",
                "cannot be told",
                BY_HAND,
            ] {
                assert!(told.message().contains(part), "{case}: {told:?}");
            }
        }
        repo.git(&["push", "-q", "origin", "feat/child"]);
        assert_eq!(asked(&repo).ok().flatten().as_deref(), found, "{case}");
    }

    // One clear remote does not answer for another.
    let repo = conflicting();
    let _remote = with_remote(&repo);
    assert_eq!(asked(&repo).unwrap(), None);
    repo.git(&["config", "remote.second.url", "elsewhere"]);
    let told = asked(&repo).expect_err("nothing says what was pushed to the second");
    assert!(told.message().contains("'second'"), "{told:?}");
    // What the message says to do works, for a name Git accepts.
    repo.git(&[
        "config",
        "--add",
        "remote.second.fetch",
        "+refs/heads/*:refs/remotes/second/*",
    ]);
    assert_eq!(asked(&repo).unwrap(), None);
}

/// The commits are on the remote under another name. They are found where that remote's
/// branches are kept, and a fetched tag beside the ones made here is not taken for one.
#[test]
fn pushed_commits_are_found_outside_refs_remotes_too() {
    let repo = conflicting();
    let _remote = with_remote(&repo);
    repo.git(&[
        "config",
        "remote.origin.fetch",
        "+refs/heads/*:refs/up/origin/*",
    ]);
    repo.git(&[
        "config",
        "--add",
        "remote.origin.fetch",
        "+refs/tags/*:refs/tags/*",
    ]);
    let (base, tip) = (repo.tip("feat/parent"), repo.tip("feat/child"));
    let asked = || published(repo.path(), "feat/child", "main", &base, &tip).unwrap();
    repo.git(&["tag", "mine", "feat/child"]);
    assert_eq!(asked(), None);
    repo.git(&["push", "-q", "origin", "feat/child:other"]);
    assert_eq!(
        asked().as_deref(),
        Some("some of its commits are already on a remote")
    );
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
    let base = repo.tip("main");
    let pushed = |branch: &str, onto: &str| pushed_as(repo.path(), branch, onto, &base).unwrap();
    assert_eq!(pushed("fresh", "main"), None);
    assert_eq!(pushed("fresh", "feat/parent"), None);

    // A local branch as upstream is no remote.
    repo.git(&["branch", "-q", "--track", "local", "feat/parent"]);
    assert_eq!(pushed("local", "main"), None);

    // Neither the target nor, as far as anybody can tell, the default branch.
    repo.git(&["config", "branch.fresh.merge", "refs/heads/release"]);
    assert_eq!(pushed("fresh", "main").as_deref(), Some("origin/release"));
}

/// `git checkout -b child origin/parent` sets the upstream to the parent's branch.
/// That is no push of the child, until its own commits are there.
#[test]
fn following_the_parents_remote_branch_is_not_a_push() {
    let repo = Repo::new();
    let _remote = with_remote(&repo);
    repo.git(&["push", "-q", "origin", "feat/parent"]);
    repo.git(&["checkout", "-q", "-b", "child", "origin/feat/parent"]);
    assert_eq!(
        repo.git(&["config", "branch.child.merge"]),
        "refs/heads/feat/parent"
    );
    repo.git(&["checkout", "-q", "main"]);
    let base = repo.tip("child");
    let tip = repo.commit("child", "own.txt", "own\n");
    let pushed = || published(repo.path(), "child", "main", &base, &tip).unwrap();
    assert_eq!(pushed(), None);
    repo.git(&["push", "-q", "origin", "child:feat/parent"]);
    assert_eq!(
        pushed().as_deref(),
        Some("it is already pushed, to origin/feat/parent")
    );
}

/// Finder leaves one in every folder it has shown.
#[test]
fn a_file_beside_the_worktrees_is_no_worktree() {
    let repo = conflicting();
    let at = repo.worktree("feat/child");
    std::fs::write(repo.path().join(".git/worktrees/.DS_Store"), "x").unwrap();
    assert!(branches_in_an_operation(repo.path()).unwrap().is_empty());
    stop_rebase(&at, &["--merge"]);
    assert!(operation_on(repo.path(), "feat/child").unwrap().is_some());
}

/// A worktree whose state cannot be read may be in the middle of a rebase.
#[cfg(unix)]
#[test]
fn a_worktree_that_cannot_be_read_is_not_passed_over() {
    use std::os::unix::fs::PermissionsExt as _;
    let repo = conflicting();
    let at = repo.worktree("feat/child");
    stop_rebase(&at, &["--merge"]);
    let worktrees = repo.path().join(".git/worktrees");
    let allow = |mode: u32| {
        std::fs::set_permissions(&worktrees, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    // Its entries can be listed and not looked at.
    allow(0o600);
    let told = branches_in_an_operation(repo.path());
    allow(0o700);
    let told = told.expect_err("nobody knows what goes on in there");
    assert!(told.message().contains("cannot read"), "{told:?}");
    assert!(told.message().contains("feat-child"), "{told:?}");
    // A link that leads nowhere is there, and cannot be read either.
    std::os::unix::fs::symlink("nowhere", worktrees.join("broken")).unwrap();
    let told = branches_in_an_operation(repo.path()).expect_err("it is there");
    assert!(told.message().contains("broken"), "{told:?}");
}

#[test]
fn an_agent_gets_the_reason_without_the_commands() {
    let refusal = format!("'a' was not restacked: it is pushed.{BY_HAND}`git rebase x`");
    let told = reason_only(&refusal);
    assert_eq!(
        told,
        "'a' was not restacked: it is pushed. A person decides this in Waylode."
    );
    assert_eq!(reason_only("why"), "why. A person decides this in Waylode.");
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

#[test]
fn the_commands_that_follow_a_remote_are_quoted_for_a_shell() {
    let told = |name: &str| {
        let remote = Remote {
            name: name.to_string(),
            follows: Vec::new(),
            leaves_out: Vec::new(),
        };
        remote.cannot_tell("feat").message().to_string()
    };
    for command in [
        "`git config --add remote.origin.fetch '+refs/heads/*:refs/remotes/origin/*'`",
        "`git fetch origin`",
    ] {
        assert!(told("origin").contains(command), "{}", told("origin"));
    }
    for command in [
        "`git config --add 'remote.a;b.fetch' '+refs/heads/*:refs/remotes/a;b/*'`",
        "`git fetch 'a;b'`",
    ] {
        assert!(told("a;b").contains(command), "{}", told("a;b"));
    }
}
