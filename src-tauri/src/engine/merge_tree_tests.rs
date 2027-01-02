// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Data-safety tests for lane integration in the object database: the target
//! ref moves only when every checkout that has it can follow, and a checkout
//! never ends up with HEAD, index and files disagreeing.

use crate::engine::git_cli::git_text;
use crate::engine::merge_tree::{HeldReason, MISSING_DIRECTORY};
use crate::engine::worktree::merge_and_teardown_requiring;
use crate::engine::worktree::{
    add_worktree_extended, merge_and_teardown_worktree, MergeTeardownError, MergeTeardownResult,
};
use crate::harness::GateArgv;
use crate::ipc_error::CommandError;
use std::path::{Path, PathBuf};

fn git(cwd: &Path, args: &[&str]) -> String {
    git_text(cwd, args)
        .unwrap_or_else(|e| panic!("git {args:?}: {}", e.message()))
        .trim()
        .to_string()
}

fn allow_all(_: &GateArgv<'_>) -> Result<(), CommandError> {
    Ok(())
}

fn init_repo(dir: &Path) {
    crate::test_support::git_in(dir, &["init", "-q", "-b", "main", "."]);
    git(dir, &["config", "user.email", "test@gitpulse.local"]);
    git(dir, &["config", "user.name", "GitPulse Tester"]);
    std::fs::write(dir.join("README.md"), "hello\n").unwrap();
    git(dir, &["add", "README.md"]);
    git(dir, &["commit", "-q", "-m", "initial"]);
    crate::test_support::trust_repo(dir);
}

/// A repository on `main` and a lane `feature-x` with one commit that edits
/// README.md (so merging it moves the checkout's files).
fn lane_fixture() -> (tempfile::TempDir, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    init_repo(dir.path());
    let lane = tempfile::tempdir().unwrap();
    add_worktree_extended(
        dir.path().to_str().unwrap(),
        lane.path().to_str().unwrap(),
        Some("feature-x"),
        None,
        false,
        false,
        None,
    )
    .unwrap();
    crate::test_support::trust_repo(lane.path());
    std::fs::write(lane.path().join("README.md"), "hello\nlane line\n").unwrap();
    git(lane.path(), &["commit", "-q", "-am", "lane edits README"]);
    (dir, lane)
}

fn merge(
    repo: &Path,
    lane: &Path,
    target: &str,
    squash: bool,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<MergeTeardownResult, MergeTeardownError> {
    merge_and_teardown_worktree(
        repo.to_str().unwrap(),
        lane.to_str().unwrap(),
        Some(target),
        squash,
        None,
        gate,
    )
}

fn staged(repo: &Path) -> String {
    git(repo, &["diff", "--cached", "--name-status"])
}

fn symbolic_head(repo: &Path) -> String {
    git(repo, &["symbolic-ref", "-q", "HEAD"])
}

fn branch_exists(repo: &Path, name: &str) -> bool {
    git_text(
        repo,
        &["rev-parse", "--verify", &format!("refs/heads/{name}")],
    )
    .is_ok()
}

/// A tracked file whose bytes are unchanged but whose mtime moved (an editor
/// save, a formatter). GitPulse's status runs without optional locks, so it
/// calls the checkout clean without refreshing the index, and `read-tree -m -u`
/// would then refuse "not uptodate" after the ref had already moved. The
/// index is refreshed first, so the integration lands and the checkout follows.
#[test]
fn a_stat_dirty_but_clean_checkout_follows_the_ref() {
    for touch_at in ["merge-tree", "update-ref"] {
        let (dir, lane) = lane_fixture();
        let repo = dir.path();
        let result = merge(repo, lane.path(), "main", false, &mut |argv: &GateArgv<
            '_,
        >| {
            if argv.first() == Some(&touch_at) {
                let file = std::fs::File::options()
                    .write(true)
                    .open(repo.join("README.md"))
                    .unwrap();
                file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5))
                    .unwrap();
            }
            Ok(())
        })
        .unwrap_or_else(|e| panic!("touch at {touch_at}: {e}"));
        assert!(result.checkout_advanced, "touch at {touch_at}: {result:?}");
        assert_eq!(symbolic_head(repo), "refs/heads/main");
        assert_eq!(staged(repo), "", "touch at {touch_at}");
        assert_eq!(git(repo, &["status", "--porcelain"]), "");
        assert_eq!(
            std::fs::read_to_string(repo.join("README.md")).unwrap(),
            "hello\nlane line\n"
        );
    }
}

/// `read-tree` fails after the compare-and-swap (here `index.lock` appears
/// between the cleanliness check and the sync). The ref goes back, so HEAD, the
/// index and the files still agree, and the lane is kept.
#[test]
fn a_checkout_that_cannot_follow_puts_the_ref_back() {
    let (dir, lane) = lane_fixture();
    let repo = dir.path();
    let before = git(repo, &["rev-parse", "refs/heads/main"]);
    let lock = repo.join(".git/index.lock");
    let in_the_way = lock.clone();
    let _injected = crate::engine::merge_tree::following::inject(move |_| {
        std::fs::write(&in_the_way, "").unwrap();
        Ok(())
    });
    let refused = merge(repo, lane.path(), "main", false, &mut allow_all).unwrap_err();
    std::fs::remove_file(&lock).ok();
    let message = refused.message().to_string();
    assert!(message.contains("nothing was merged"), "{message}");
    assert_eq!(git(repo, &["rev-parse", "refs/heads/main"]), before);
    assert_eq!(symbolic_head(repo), "refs/heads/main");
    assert_eq!(staged(repo), "");
    assert_eq!(git(repo, &["status", "--porcelain"]), "");
    assert!(lane.path().exists() && branch_exists(repo, "feature-x"));
}

/// A checkout whose `index.lock` is already held is refused before the ref
/// moves, naming the checkout.
#[test]
fn a_held_index_lock_refuses_before_anything_moves() {
    let (dir, lane) = lane_fixture();
    let repo = dir.path();
    let before = git(repo, &["rev-parse", "refs/heads/main"]);
    std::fs::write(repo.join(".git/index.lock"), "").unwrap();
    let refused = merge(repo, lane.path(), "main", false, &mut allow_all).unwrap_err();
    std::fs::remove_file(repo.join(".git/index.lock")).ok();
    let MergeTeardownError::Held { reason, path, .. } = refused else {
        panic!("{refused:?}");
    };
    assert_eq!(reason, HeldReason::CheckoutLocked);
    assert!(path.is_some());
    assert_eq!(git(repo, &["rev-parse", "refs/heads/main"]), before);
    assert!(lane.path().exists() && branch_exists(repo, "feature-x"));
}

/// An overlapping dirty main checkout is not detached and not moved: the
/// integration is refused with a typed reason and nothing changes, so a live
/// session in it keeps its branch and its uncommitted edit.
#[test]
fn a_dirty_main_checkout_refuses_and_stays_attached() {
    for squash in [false, true] {
        let (dir, lane) = lane_fixture();
        let repo = dir.path();
        std::fs::write(repo.join("README.md"), "in progress\n").unwrap();
        let before = git(repo, &["rev-parse", "refs/heads/main"]);
        let porcelain = git(repo, &["status", "--porcelain"]);
        let refused = merge(repo, lane.path(), "main", squash, &mut allow_all).unwrap_err();
        let MergeTeardownError::Held {
            reason,
            path,
            message,
        } = refused
        else {
            panic!("squash={squash}: {refused:?}");
        };
        assert_eq!(reason, HeldReason::CheckoutDirty, "{message}");
        assert!(path.is_some(), "{message}");
        assert_eq!(git(repo, &["rev-parse", "refs/heads/main"]), before);
        assert_eq!(symbolic_head(repo), "refs/heads/main", "squash={squash}");
        assert_eq!(git(repo, &["status", "--porcelain"]), porcelain);
        assert!(lane.path().exists() && branch_exists(repo, "feature-x"));
    }
}

/// The target is checked out in a sibling worktree, not the main checkout.
/// `git branch -f` refuses that; `update-ref` does not, so the engine looks.
fn sibling_fixture() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    PathBuf,
    tempfile::TempDir,
    PathBuf,
) {
    let dir = tempfile::tempdir().unwrap();
    init_repo(dir.path());
    let sibling_dir = tempfile::tempdir().unwrap();
    let sibling = sibling_dir.path().join("integ");
    git(
        dir.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "integ",
            sibling.to_str().unwrap(),
        ],
    );
    crate::test_support::trust_repo(&sibling);
    let lane_dir = tempfile::tempdir().unwrap();
    let lane = lane_dir.path().join("lane");
    git(
        dir.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature-y",
            lane.to_str().unwrap(),
            "integ",
        ],
    );
    crate::test_support::trust_repo(&lane);
    std::fs::write(lane.join("y.txt"), "y\n").unwrap();
    git(&lane, &["add", "y.txt"]);
    git(&lane, &["commit", "-q", "-m", "y"]);
    (dir, sibling_dir, sibling, lane_dir, lane)
}

#[test]
fn a_clean_sibling_checkout_of_the_target_follows_the_ref() {
    let (dir, _sibling_dir, sibling, _lane_dir, lane) = sibling_fixture();
    let result = merge(dir.path(), &lane, "integ", false, &mut allow_all).unwrap();
    assert!(result.checkout_advanced, "{result:?}");
    assert_eq!(git(&sibling, &["status", "--porcelain"]), "");
    assert_eq!(staged(&sibling), "");
    assert!(sibling.join("y.txt").exists(), "the sibling did not follow");
    assert_eq!(symbolic_head(&sibling), "refs/heads/integ");
}

/// The commands that move a checkout after the ref are judged for that checkout,
/// whichever one it is, and the rest for the repository.
#[test]
fn a_checkout_is_brought_along_under_its_own_name() {
    let judged = |repo: &Path, lane: &Path, target: &str| {
        let mut asked: Vec<(String, std::path::PathBuf)> = Vec::new();
        let result = merge(repo, lane, target, false, &mut |argv: &GateArgv<'_>| {
            let root = argv.root(repo.to_str().unwrap()).unwrap();
            asked.push((argv[0].to_string(), Path::new(root).canonicalize().unwrap()));
            Ok(())
        })
        .unwrap();
        assert!(result.checkout_advanced, "{result:?}");
        asked
    };
    let expect = |asked: Vec<(String, std::path::PathBuf)>, repo: &Path, checkout: &Path| {
        let (repo, checkout) = (
            repo.canonicalize().unwrap(),
            checkout.canonicalize().unwrap(),
        );
        for moves in ["update-index", "read-tree"] {
            assert!(asked.iter().any(|(verb, _)| verb == moves), "{asked:?}");
        }
        for (verb, root) in &asked {
            let follows = matches!(verb.as_str(), "update-index" | "read-tree");
            assert_eq!(
                root,
                if follows { &checkout } else { &repo },
                "{verb}: {asked:?}"
            );
        }
    };
    let (dir, lane) = lane_fixture();
    expect(
        judged(dir.path(), lane.path(), "main"),
        dir.path(),
        dir.path(),
    );
    let (dir, _sibling_dir, sibling, _lane_dir, lane) = sibling_fixture();
    expect(judged(dir.path(), &lane, "integ"), dir.path(), &sibling);
}

#[test]
fn a_dirty_sibling_checkout_of_the_target_refuses_and_is_untouched() {
    let (dir, _sibling_dir, sibling, _lane_dir, lane) = sibling_fixture();
    std::fs::write(sibling.join("y.txt"), "someone's work\n").unwrap();
    let before = git(dir.path(), &["rev-parse", "refs/heads/integ"]);
    let refused = merge(dir.path(), &lane, "integ", false, &mut allow_all).unwrap_err();
    let MergeTeardownError::Held {
        reason,
        path,
        message,
    } = refused
    else {
        panic!("{refused:?}");
    };
    assert_eq!(reason, HeldReason::CheckoutDirty, "{message}");
    assert!(path.unwrap().ends_with("integ"), "{message}");
    assert_eq!(git(dir.path(), &["rev-parse", "refs/heads/integ"]), before);
    assert_eq!(symbolic_head(&sibling), "refs/heads/integ");
    assert_eq!(git(&sibling, &["status", "--porcelain"]), "?? y.txt");
    assert!(lane.exists() && branch_exists(dir.path(), "feature-y"));
}

#[test]
fn prepare_with_message_records_custom_commit_message() {
    let (dir, _lane) = lane_fixture();
    let repo = dir.path();
    let target_sha = git(repo, &["rev-parse", "refs/heads/main"]);
    let branch_sha = git(repo, &["rev-parse", "refs/heads/feature-x"]);
    let candidate = crate::engine::merge_tree::prepare_with_message(
        repo,
        "feature-x",
        "main",
        &target_sha,
        &branch_sha,
        true,
        Some("Custom squash landing message"),
        &mut None,
        &mut Default::default(),
        &mut allow_all,
    )
    .unwrap();
    assert_eq!(
        git(repo, &["log", "-1", "--format=%s", &candidate]),
        "Custom squash landing message"
    );
}

#[test]
fn prepare_refuses_a_branch_that_adds_a_credential() {
    let (dir, lane) = lane_fixture();
    let repo = dir.path();
    let key = crate::leak_scan::tests::aws_key_id();
    std::fs::write(lane.path().join("aws.env"), format!("KEY={key}\n")).unwrap();
    git(lane.path(), &["add", "aws.env"]);
    git(lane.path(), &["commit", "-q", "-m", "adds a key"]);
    let target_sha = git(repo, &["rev-parse", "refs/heads/main"]);
    let branch_sha = git(repo, &["rev-parse", "refs/heads/feature-x"]);
    for squash in [false, true] {
        let refused = crate::engine::merge_tree::prepare(
            repo,
            "feature-x",
            "main",
            &target_sha,
            &branch_sha,
            squash,
            &mut None,
            &mut Default::default(),
            &mut allow_all,
        )
        .unwrap_err();
        let crate::engine::merge_tree::IntegrateFailure::Refused { message } = refused else {
            panic!("squash {squash}: {refused:?}");
        };
        assert!(message.contains("Landing blocked by the secret scan"));
        assert!(message.contains("aws.env:1"));
        assert!(!message.contains(&key), "the refusal repeats the value");
    }
}

/// A sibling whose directory is gone cannot be shown clean, so it refuses.
#[test]
fn a_sibling_checkout_that_cannot_be_read_refuses() {
    let (dir, sibling_dir, sibling, _lane_dir, lane) = sibling_fixture();
    std::fs::remove_dir_all(&sibling).unwrap();
    let before = git(dir.path(), &["rev-parse", "refs/heads/integ"]);
    let refused = merge(dir.path(), &lane, "integ", false, &mut allow_all).unwrap_err();
    drop(sibling_dir);
    let MergeTeardownError::Held {
        reason, message, ..
    } = refused
    else {
        panic!("{refused:?}");
    };
    assert_eq!(reason, HeldReason::CheckoutUnreadable);
    assert!(message.contains(MISSING_DIRECTORY), "{message}");
    let said = |what: &str| message.find(what);
    let repair = said("git worktree repair <its new path>");
    assert!(repair.is_some() && repair < said("git worktree prune"));
    assert_eq!(git(dir.path(), &["rev-parse", "refs/heads/integ"]), before);
    assert!(lane.exists() && branch_exists(dir.path(), "feature-y"));
}

fn write_hook(repo: &Path, name: &str, body: &str, executable: bool) {
    let hook = repo.join(".git/hooks").join(name);
    crate::test_support::write_git_script(&hook, body, executable);
}

/// `commit-tree` runs no hooks. The wave does not land a commit behind a
/// pre-commit hook (a secret scanner, say); it holds with a typed reason.
#[test]
fn the_wave_refuses_a_commit_that_would_skip_an_active_hook() {
    let (dir, lane) = lane_fixture();
    let repo = dir.path();
    write_hook(repo, "pre-commit", "#!/bin/sh\nexit 1\n", true);
    let before = git(repo, &["rev-parse", "refs/heads/main"]);
    let mut asked = Vec::new();
    let refused = merge_and_teardown_requiring(
        repo.to_str().unwrap(),
        lane.path().to_str().unwrap(),
        Some("main"),
        true,
        None,
        crate::engine::HookCaller::Person,
        true,
        &mut |argv: &GateArgv<'_>| {
            asked.push(argv.join(" "));
            Ok(())
        },
    )
    .unwrap_err();
    let MergeTeardownError::Held {
        reason, message, ..
    } = refused
    else {
        panic!("{refused:?}");
    };
    assert_eq!(reason, HeldReason::CommitHooks);
    assert!(message.contains("pre-commit"), "{message}");
    assert!(
        !asked
            .iter()
            .any(|a| a.starts_with("commit-tree") || a.starts_with("update-ref")),
        "{asked:?}"
    );
    assert_eq!(git(repo, &["rev-parse", "refs/heads/main"]), before);
    assert!(lane.path().exists() && branch_exists(repo, "feature-x"));
}

/// The hook check follows what git would run: a hook without the executable
/// bit is not active on Unix, and `core.hooksPath` replaces the default
/// directory on every platform.
#[test]
fn active_hooks_follow_the_executable_bit_and_hooks_path() {
    let (dir, _lane) = lane_fixture();
    let repo = dir.path();
    #[cfg(unix)]
    {
        write_hook(repo, "pre-commit", "#!/bin/sh\nexit 1\n", false);
        assert!(
            crate::engine::merge_tree::active_commit_hooks_with(repo, false, &mut allow_all)
                .unwrap()
                .is_empty()
        );
    }
    write_hook(repo, "commit-msg", "#!/bin/sh\nexit 1\n", true);
    assert_eq!(
        crate::engine::merge_tree::active_commit_hooks_with(repo, false, &mut allow_all).unwrap(),
        ["commit-msg"]
    );
    let elsewhere = tempfile::tempdir().unwrap();
    git(
        repo,
        &[
            "config",
            "core.hooksPath",
            &crate::test_support::sh_path(elsewhere.path()),
        ],
    );
    assert!(
        crate::engine::merge_tree::active_commit_hooks_with(repo, false, &mut allow_all)
            .unwrap()
            .is_empty()
    );
    crate::test_support::write_git_script(
        &elsewhere.path().join("pre-merge-commit"),
        "#!/bin/sh\nexit 0\n",
        true,
    );
    assert_eq!(
        crate::engine::merge_tree::active_commit_hooks_with(repo, false, &mut allow_all).unwrap(),
        ["pre-merge-commit"]
    );
}

/// A fast-forward records no commit, so there is nothing a hook would have
/// judged: an active hook does not stop it.
#[test]
fn a_fast_forward_lands_past_an_active_hook() {
    let (dir, lane) = lane_fixture();
    let repo = dir.path();
    write_hook(repo, "pre-commit", "#!/bin/sh\nexit 1\n", true);
    let result = merge_and_teardown_requiring(
        repo.to_str().unwrap(),
        lane.path().to_str().unwrap(),
        Some("main"),
        false,
        None,
        crate::engine::HookCaller::Person,
        true,
        &mut allow_all,
    )
    .unwrap();
    assert!(result.merged && !result.checkout_fallback, "{result:?}");
}

/// The panel is not left without a way to merge: with an active hook it takes
/// the in-checkout merge, which runs the hook, and says so.
#[test]
fn the_panel_merges_in_the_checkout_when_a_hook_is_active() {
    let (dir, lane) = lane_fixture();
    let repo = dir.path();
    let marker = repo.join("hook-ran.marker");
    write_hook(
        repo,
        "pre-commit",
        &format!(
            "#!/bin/sh\necho ran > {}\nexit 0\n",
            crate::test_support::sh_quote(&marker)
        ),
        true,
    );
    let result = merge(repo, lane.path(), "main", true, &mut allow_all).unwrap();
    assert!(result.checkout_fallback, "{result:?}");
    let note = result.checkout_note.expect("the fallback is visible");
    assert!(note.contains("pre-commit"), "{note}");
    assert!(marker.exists(), "the hook did not run");
    assert!(repo.join("README.md").exists());
    std::fs::remove_file(&marker).ok();
}

/// And when that hook refuses the commit, the squash stays staged for the
/// person to finish or undo, the lane is kept, and nothing is torn down.
#[test]
fn a_hook_that_refuses_the_panels_squash_keeps_the_lane() {
    let (dir, lane) = lane_fixture();
    let repo = dir.path();
    write_hook(
        repo,
        "pre-commit",
        "#!/bin/sh\necho refusing this commit >&2\nexit 1\n",
        true,
    );
    let refused = merge(repo, lane.path(), "main", true, &mut allow_all)
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("could not be committed") && refused.contains("git reset --merge"),
        "{refused}"
    );
    assert!(lane.path().exists() && branch_exists(repo, "feature-x"));
    assert_eq!(git(repo, &["diff", "--cached", "--name-only"]), "README.md");
}

/// Making the pooled checkout clears its own stale record. The record of a
/// worktree whose directory is away (an unmounted disk) is not its to clear.
#[test]
fn making_the_pooled_checkout_keeps_the_record_of_a_worktree_that_is_away() {
    let dir = tempfile::tempdir().unwrap();
    init_repo(dir.path());
    let repo = dir.path();
    let holder = tempfile::tempdir().unwrap();
    let other = holder.path().join("other");
    git(
        repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "other",
            other.to_str().unwrap(),
        ],
    );
    let head = git(repo, &["rev-parse", "HEAD"]);
    let verify = |repo: &Path| {
        let mut pooled = None;
        crate::engine::merge_tree::verify_in_scratch(
            repo,
            &head,
            &mut |scratch, _| {
                pooled = Some(scratch.to_path_buf());
                Ok(())
            },
            &mut allow_all,
        )
        .unwrap();
        pooled.unwrap()
    };
    std::fs::rename(&other, holder.path().join("away")).unwrap();
    let pooled = verify(repo);
    let listed = || git(repo, &["worktree", "list", "--porcelain"]);
    assert!(listed().contains("refs/heads/other"), "{}", listed());
    // Its own directory gone, its own record stale: made again, in the pool.
    std::fs::remove_dir_all(&pooled).unwrap();
    assert_eq!(verify(repo), pooled);
    assert!(listed().contains("refs/heads/other"), "{}", listed());
}

#[test]
fn verify_in_scratch_reuses_pooled_cow_worktree_and_preserves_target_and_node_modules() {
    let dir = tempfile::tempdir().unwrap();
    init_repo(dir.path());
    let repo = dir.path();

    std::fs::write(repo.join(".gitignore"), "target/\nnode_modules/\n").unwrap();
    git(repo, &["add", ".gitignore"]);
    git(repo, &["commit", "-q", "-m", "gitignore"]);
    let c1 = git(repo, &["rev-parse", "HEAD"]);

    // Seed target/ and node_modules/ in anchor repo so CoW seeding populates them.
    std::fs::create_dir_all(repo.join("target/debug")).unwrap();
    std::fs::write(repo.join("target/debug/seed.o"), "seed-obj").unwrap();
    std::fs::create_dir_all(repo.join("node_modules/pkg")).unwrap();
    std::fs::write(
        repo.join("node_modules/pkg/index.js"),
        "module.exports = 1;\n",
    )
    .unwrap();

    // target/ is seeded only by a real clone, never byte-copied
    // (cow_clone::CARGO_TARGET_DIR): ask this volume whether it clones, the way
    // the seeding will, so the assertion below is the product's answer here
    // (APFS clones; ext4 and NTFS do not).
    let common = crate::engine::git_cli::resolve_git_common_dir(repo).unwrap();
    let probe = common.join("cow-probe.o");
    let volume_clones =
        crate::engine::cow_clone::reflink_copy_file(&repo.join("target/debug/seed.o"), &probe)
            .unwrap()
            .is_cow;
    std::fs::remove_file(&probe).unwrap();

    // Create a second commit c2.
    std::fs::write(repo.join("README.md"), "hello v2\n").unwrap();
    std::fs::write(repo.join("new_file.txt"), "from c2\n").unwrap();
    git(repo, &["add", "README.md", "new_file.txt"]);
    git(repo, &["commit", "-q", "-m", "c2"]);
    let c2 = git(repo, &["rev-parse", "HEAD"]);
    // Move main back to c1 so c2 is an unmerged candidate commit.
    git(repo, &["reset", "--hard", "-q", &c1]);

    let mut first_scratch = None;
    crate::engine::merge_tree::verify_in_scratch(
        repo,
        &c1,
        &mut |scratch, oid| {
            assert_eq!(oid, c1);
            assert!(
                scratch.ends_with("gitpulse/verify-scratch/worktree"),
                "expected pooled scratch path, got {}",
                scratch.display()
            );
            assert_eq!(
                scratch.join("target/debug/seed.o").exists(),
                volume_clones,
                "target/ is seeded exactly when the volume clones"
            );
            assert!(scratch.join("node_modules/pkg/index.js").exists());
            // A build here writes target/ whether or not it was seeded; what
            // it writes must survive the next pooled run.
            std::fs::create_dir_all(scratch.join("target/debug")).unwrap();
            std::fs::write(scratch.join("target/debug/incremental.o"), "inc").unwrap();
            std::fs::write(scratch.join("node_modules/.cache.json"), "{}").unwrap();
            std::fs::write(scratch.join("stray_build.tmp"), "junk").unwrap();
            first_scratch = Some(scratch.to_path_buf());
            Ok(())
        },
        &mut allow_all,
    )
    .unwrap();

    let mut second_scratch = None;
    crate::engine::merge_tree::verify_in_scratch(
        repo,
        &c2,
        &mut |scratch, oid| {
            assert_eq!(oid, c2);
            second_scratch = Some(scratch.to_path_buf());
            assert!(
                scratch.join("target/debug/incremental.o").exists(),
                "target/ must be preserved across consecutive pooled runs"
            );
            assert!(
                scratch.join("node_modules/.cache.json").exists(),
                "node_modules/ must be preserved across consecutive pooled runs"
            );
            assert!(
                !scratch.join("stray_build.tmp").exists(),
                "stray untracked files must be cleaned"
            );
            assert_eq!(
                std::fs::read_to_string(scratch.join("new_file.txt")).unwrap(),
                "from c2\n"
            );
            assert_eq!(git(scratch, &["rev-parse", "HEAD"]), c2);
            Ok(())
        },
        &mut allow_all,
    )
    .unwrap();

    assert_eq!(first_scratch, second_scratch);
}

#[test]
fn verify_in_scratch_falls_back_to_temp_dir_when_pool_busy_or_low_disk() {
    let dir = tempfile::tempdir().unwrap();
    init_repo(dir.path());
    let repo = dir.path();
    let head = git(repo, &["rev-parse", "HEAD"]);

    let common = crate::engine::git_cli::resolve_git_common_dir(repo).unwrap();
    let pool_root = common.join("gitpulse").join("verify-scratch");
    std::fs::create_dir_all(&pool_root).unwrap();
    let lock_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(pool_root.join("pool.lock"))
        .unwrap();
    lock_file.try_lock().unwrap();

    let mut busy_path = None;
    crate::engine::merge_tree::verify_in_scratch(
        repo,
        &head,
        &mut |scratch, _| {
            busy_path = Some(scratch.to_path_buf());
            assert!(
                !scratch.ends_with("gitpulse/verify-scratch/worktree"),
                "busy pool must fall back to detached temp_dir"
            );
            Ok(())
        },
        &mut allow_all,
    )
    .unwrap();
    assert!(
        !busy_path.unwrap().exists(),
        "temp_dir scratch must be removed"
    );
    lock_file.unlock().unwrap();

    let mut low_disk_path = None;
    let low_report = crate::engine::merge_tree::verify_in_scratch_with_free_space(
        repo,
        &head,
        Some(&mut |scratch: &std::path::Path, _: &str| {
            low_disk_path = Some(scratch.to_path_buf());
            assert!(
                !scratch.ends_with("gitpulse/verify-scratch/worktree"),
                "low disk must fall back to detached temp_dir"
            );
            Ok(())
        }),
        &mut allow_all,
        |_| crate::sysload::Reading::Value(crate::sysload::LOW_DISK_FLOOR - 1),
    )
    .unwrap();
    assert_eq!(
        low_report.fallback,
        Some(crate::engine::merge_tree::ScratchFallback::LowDisk)
    );
    assert!(
        !low_disk_path.unwrap().exists(),
        "low-disk temp_dir scratch must be removed"
    );
}

#[test]
fn land_advances_green_ref_after_verify_in_scratch_and_stays_nonfatal_on_rewind() {
    let (dir, lane) = lane_fixture();
    let repo = dir.path();
    let target_sha = git(repo, &["rev-parse", "refs/heads/main"]);
    let branch_sha = git(repo, &["rev-parse", "refs/heads/feature-x"]);

    let candidate = crate::engine::merge_tree::prepare(
        repo,
        "feature-x",
        "main",
        &target_sha,
        &branch_sha,
        false,
        &mut None,
        &mut Default::default(),
        &mut allow_all,
    )
    .unwrap();
    crate::engine::merge_tree::verify_in_scratch(
        repo,
        &candidate,
        &mut |scratch, _| {
            assert_eq!(git(scratch, &["rev-parse", "HEAD"]), candidate);
            Ok(())
        },
        &mut allow_all,
    )
    .unwrap();
    let touch = crate::engine::merge_tree::checkout_holders_for_target(repo, "main").unwrap();
    let landed = crate::engine::merge_tree::land(
        repo,
        "feature-x",
        "main",
        &target_sha,
        &candidate,
        &touch,
        &mut allow_all,
    )
    .unwrap();
    assert!(
        landed.green_ref_note.is_none(),
        "{:?}",
        landed.green_ref_note
    );
    assert_eq!(
        git(repo, &["rev-parse", "--verify", "refs/gitpulse/green/main"]),
        landed.candidate_oid
    );

    // Create a diverged commit on refs/gitpulse/green/main so advance_green_ref refuses rewind,
    // and verify a subsequent verified land() still succeeds with an advisory note.
    let diverged_tree = git(repo, &["rev-parse", &format!("{target_sha}^{{tree}}")]);
    let diverged_commit = git(
        repo,
        &["commit-tree", &diverged_tree, "-m", "diverged green"],
    );
    git(
        repo,
        &["update-ref", "refs/gitpulse/green/main", &diverged_commit],
    );

    std::fs::write(lane.path().join("second.txt"), "second\n").unwrap();
    git(lane.path(), &["add", "second.txt"]);
    git(lane.path(), &["commit", "-q", "-m", "second commit"]);
    let target_sha2 = git(repo, &["rev-parse", "refs/heads/main"]);
    let branch_sha2 = git(repo, &["rev-parse", "refs/heads/feature-x"]);
    let candidate2 = crate::engine::merge_tree::prepare(
        repo,
        "feature-x",
        "main",
        &target_sha2,
        &branch_sha2,
        false,
        &mut None,
        &mut Default::default(),
        &mut allow_all,
    )
    .unwrap();
    crate::engine::merge_tree::verify_in_scratch(
        repo,
        &candidate2,
        &mut |_, _| Ok(()),
        &mut allow_all,
    )
    .unwrap();
    let touch2 = crate::engine::merge_tree::checkout_holders_for_target(repo, "main").unwrap();
    let landed2 = crate::engine::merge_tree::land(
        repo,
        "feature-x",
        "main",
        &target_sha2,
        &candidate2,
        &touch2,
        &mut allow_all,
    )
    .unwrap();
    assert_eq!(
        git(repo, &["rev-parse", "refs/heads/main"]),
        landed2.candidate_oid
    );
    assert!(
        landed2
            .green_ref_note
            .as_deref()
            .is_some_and(|n| n.contains("advisory:")),
        "expected advisory green_ref_note, got {:?}",
        landed2.green_ref_note
    );
    // Green ref was not rewound/clobbered.
    assert_eq!(
        git(repo, &["rev-parse", "--verify", "refs/gitpulse/green/main"]),
        diverged_commit
    );
}

#[test]
fn a_busy_pool_falls_back_loudly_and_the_report_names_the_reason() {
    use crate::engine::merge_tree::ScratchFallback;
    let dir = tempfile::tempdir().unwrap();
    init_repo(dir.path());
    let repo = dir.path();
    let head = git(repo, &["rev-parse", "HEAD"]);

    let common = crate::engine::git_cli::resolve_git_common_dir(repo).unwrap();
    let pool_root = common.join("gitpulse").join("verify-scratch");
    std::fs::create_dir_all(&pool_root).unwrap();
    let lock_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(pool_root.join("pool.lock"))
        .unwrap();
    lock_file.try_lock().unwrap();

    let mut seen = None;
    let report = crate::engine::merge_tree::verify_in_scratch_with_free_space(
        repo,
        &head,
        Some(&mut |scratch: &std::path::Path, _: &str| {
            seen = Some(scratch.to_path_buf());
            Ok(())
        }),
        &mut allow_all,
        crate::sysload::free_bytes,
    )
    .unwrap();
    assert_eq!(report.fallback, Some(ScratchFallback::PoolBusy));
    assert_eq!(ScratchFallback::PoolBusy.reason(), "pool busy");
    assert!(ScratchFallback::PoolBusy.note().contains("pool busy"));
    assert!(report.verified, "the verifier ran and passed");
    assert!(
        !seen
            .unwrap()
            .starts_with(crate::test_support::plain_git_path(&pool_root)),
        "a busy pool must not be used"
    );
    lock_file.unlock().unwrap();

    // With the pool free there is no fallback to report.
    let pooled = crate::engine::merge_tree::verify_in_scratch_with_free_space(
        repo,
        &head,
        Some(&mut |_: &std::path::Path, _: &str| Ok(())),
        &mut allow_all,
        crate::sysload::free_bytes,
    )
    .unwrap();
    assert_eq!(pooled.fallback, None);

    // A checkout with no verifier is not a verdict.
    let checkout_only = crate::engine::merge_tree::verify_in_scratch_with_free_space(
        repo,
        &head,
        None,
        &mut allow_all,
        crate::sysload::free_bytes,
    )
    .unwrap();
    assert!(!checkout_only.verified);
}

#[test]
fn bounded_scratch_pool_allows_two_concurrent_verifiers_and_falls_back_on_low_disk() {
    use crate::engine::merge_tree::{verify_in_scratch_with_pool_capacity, ScratchFallback};
    use std::sync::{Arc, Barrier, Mutex};

    let dir = tempfile::tempdir().unwrap();
    init_repo(dir.path());
    let repo = dir.path().to_path_buf();
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let common = crate::engine::git_cli::resolve_git_common_dir(&repo).unwrap();
    let pool_root = common.join("gitpulse").join("verify-scratch");

    let barrier = Arc::new(Barrier::new(2));
    let seen_paths: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));

    let handles: Vec<_> = (0..2)
        .map(|_| {
            let repo = repo.clone();
            let head = head.clone();
            let barrier = Arc::clone(&barrier);
            let seen_paths = Arc::clone(&seen_paths);
            std::thread::spawn(move || {
                let mut gate = allow_all;
                verify_in_scratch_with_pool_capacity(
                    &repo,
                    &head,
                    Some(&mut |scratch: &Path, _: &str| {
                        seen_paths.lock().unwrap().push(scratch.to_path_buf());
                        barrier.wait();
                        Ok(())
                    }),
                    &mut gate,
                    crate::sysload::free_bytes,
                    2,
                )
                .unwrap()
            })
        })
        .collect();

    for h in handles {
        let report = h.join().expect("pooled verifier thread must not panic");
        assert!(report.verified);
        assert_eq!(
            report.fallback, None,
            "two concurrent verifiers must both use pooled slots without fallback"
        );
    }

    let paths = seen_paths.lock().unwrap();
    assert_eq!(paths.len(), 2);
    assert_ne!(
        paths[0], paths[1],
        "concurrent pooled verifiers must use distinct scratch worktrees"
    );
    assert!(
        paths
            .iter()
            .all(|p| p.starts_with(crate::test_support::plain_git_path(&pool_root))),
        "both scratch paths must live under pool root: {paths:?}"
    );

    // Low disk headroom triggers fallback instead of allocating pooled worktrees.
    let low_disk = verify_in_scratch_with_pool_capacity(
        &repo,
        &head,
        Some(&mut |_: &Path, _: &str| Ok(())),
        &mut allow_all,
        |_| crate::sysload::Reading::Value(0),
        2,
    )
    .unwrap();
    assert!(low_disk.verified);
    assert!(
        matches!(low_disk.fallback, Some(ScratchFallback::LowDisk)),
        "expected LowDisk fallback when free space is 0, got {:?}",
        low_disk.fallback
    );
}

#[test]
fn join_alternate_object_dirs_appends_without_overwriting() {
    let existing = std::env::join_paths([Path::new("/tmp/alt-one"), Path::new("/tmp/alt-two")])
        .expect("join existing paths");
    let joined = crate::engine::git_cli::join_alternate_object_dirs(
        Some(existing.as_os_str()),
        Path::new("/tmp/quarantine-dir"),
    )
    .expect("join_alternate_object_dirs must succeed");
    let parts: Vec<PathBuf> = std::env::split_paths(&joined).collect();
    assert_eq!(
        parts,
        vec![
            PathBuf::from("/tmp/alt-one"),
            PathBuf::from("/tmp/alt-two"),
            PathBuf::from("/tmp/quarantine-dir"),
        ]
    );

    let solo =
        crate::engine::git_cli::join_alternate_object_dirs(None, Path::new("/tmp/quarantine-only"))
            .expect("join_alternate_object_dirs with None must succeed");
    let solo_parts: Vec<PathBuf> = std::env::split_paths(&solo).collect();
    assert_eq!(solo_parts, vec![PathBuf::from("/tmp/quarantine-only")]);
}

/// A single quarantine directory is one alternate, never a list: one whose
/// path holds the list separator cannot be handed to git, so the check is
/// refused rather than run against alternates split out of that path.
#[cfg(unix)]
#[test]
fn scratch_refuses_a_single_alternate_dir_holding_the_list_separator() {
    use crate::engine::merge_tree::{
        verify_in_scratch_with_pool_capacity_and_alternates, IntegrateFailure,
    };

    let dir = tempfile::tempdir().unwrap();
    init_repo(dir.path());
    let repo = dir.path();
    let head = git(repo, &["rev-parse", "HEAD"]);
    let mut verified = false;
    let result = verify_in_scratch_with_pool_capacity_and_alternates(
        repo,
        &head,
        Some(&mut |_: &Path, _: &str| {
            verified = true;
            Ok(())
        }),
        &mut allow_all,
        crate::sysload::free_bytes,
        2,
        Some(Path::new("/nonexistent/quarantine:objects")),
    );
    assert!(
        matches!(result, Err(IntegrateFailure::Refused { .. })),
        "a separator-bearing quarantine dir must be refused, got {:?}",
        result.as_ref().map(|r| r.verified)
    );
    assert!(
        !verified,
        "the verifier must not run against split alternates"
    );
}

#[test]
fn scratch_pooled_and_detached_checkouts_resolve_quarantined_commit_without_migrating() {
    use crate::engine::merge_tree::{
        verify_in_scratch_with_pool_capacity_and_alternates, ScratchFallback,
    };
    use crate::engine::object_quarantine::{MergeOutcome, ObjectQuarantine};
    use std::collections::BTreeSet;
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    init_repo(dir.path());
    let repo = dir.path();
    let base = git(repo, &["rev-parse", "HEAD"]);

    // Create two side branches so we can merge them inside an ObjectQuarantine
    // without migrating the resulting commit into `<common>/objects/pack/`.
    git(repo, &["checkout", "-b", "q-branch-a"]);
    std::fs::write(repo.join("quarantined_a.txt"), "from-a\n").unwrap();
    git(repo, &["add", "quarantined_a.txt"]);
    git(repo, &["commit", "-m", "add a"]);
    let oid_a = git(repo, &["rev-parse", "HEAD"]);

    git(repo, &["checkout", "-b", "q-branch-b", &base]);
    std::fs::write(repo.join("quarantined_b.txt"), "from-b\n").unwrap();
    git(repo, &["add", "quarantined_b.txt"]);
    git(repo, &["commit", "-m", "add b"]);
    let oid_b = git(repo, &["rev-parse", "HEAD"]);

    git(repo, &["checkout", &base]);

    let common = crate::engine::git_cli::resolve_git_common_dir(repo).unwrap();
    let list_packs = || -> BTreeSet<String> {
        let pack_dir = common.join("objects").join("pack");
        std::fs::read_dir(&pack_dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| name.ends_with(".pack") || name.ends_with(".idx"))
            .collect()
    };
    let packs_before = list_packs();

    let quarantine = ObjectQuarantine::new(repo).expect("create quarantine");
    let deadline = Instant::now() + Duration::from_secs(30);
    let tree1 = match quarantine
        .merge_tree(repo, &oid_a, &oid_b, deadline)
        .expect("quarantined merge-tree")
    {
        MergeOutcome::Clean { tree } => tree,
        other => panic!("expected clean merge, got {other:?}"),
    };
    let commit1_run = quarantine
        .run(
            repo,
            &[
                "commit-tree",
                &tree1,
                "-p",
                &oid_a,
                "-p",
                &oid_b,
                "-m",
                "quarantined commit 1",
            ],
            deadline,
        )
        .expect("quarantined commit-tree 1");
    assert!(commit1_run.success);
    let q_commit1 = String::from_utf8_lossy(&commit1_run.stdout)
        .trim()
        .to_string();

    let commit2_run = quarantine
        .run(
            repo,
            &[
                "commit-tree",
                &tree1,
                "-p",
                &q_commit1,
                "-m",
                "quarantined commit 2",
            ],
            deadline,
        )
        .expect("quarantined commit-tree 2");
    assert!(commit2_run.success);
    let q_commit2 = String::from_utf8_lossy(&commit2_run.stdout)
        .trim()
        .to_string();

    // Confirm neither quarantined commit exists in the main object store.
    assert!(
        crate::engine::git_cli::git_text(
            repo,
            &["rev-parse", "--verify", &format!("{q_commit1}^{{commit}}")]
        )
        .is_err(),
        "quarantined commit must not be present in main ODB"
    );

    // 1. Pooled checkout (initial `worktree add --detach`).
    let pooled_first = verify_in_scratch_with_pool_capacity_and_alternates(
        repo,
        &q_commit1,
        Some(&mut |scratch: &Path, _: &str| {
            assert_eq!(
                std::fs::read_to_string(scratch.join("quarantined_a.txt")).unwrap(),
                "from-a\n"
            );
            assert_eq!(
                std::fs::read_to_string(scratch.join("quarantined_b.txt")).unwrap(),
                "from-b\n"
            );
            Ok(())
        }),
        &mut allow_all,
        crate::sysload::free_bytes,
        2,
        Some(quarantine.path()),
    )
    .expect("pooled scratch checkout must resolve quarantined commit");
    assert!(pooled_first.verified);
    assert_eq!(pooled_first.fallback, None);

    // 2. Pooled reset (`clean`, `read-tree`, `update-ref`) on the same pooled worktree.
    let pooled_reset = verify_in_scratch_with_pool_capacity_and_alternates(
        repo,
        &q_commit2,
        Some(&mut |scratch: &Path, _: &str| {
            assert!(scratch.join("quarantined_a.txt").exists());
            assert!(scratch.join("quarantined_b.txt").exists());
            Ok(())
        }),
        &mut allow_all,
        crate::sysload::free_bytes,
        2,
        Some(quarantine.path()),
    )
    .expect("pooled scratch reset must resolve second quarantined commit");
    assert!(pooled_reset.verified);
    assert_eq!(pooled_reset.fallback, None);

    // 3. Detached temp_dir checkout fallback (forced via LowDisk).
    let detached = verify_in_scratch_with_pool_capacity_and_alternates(
        repo,
        &q_commit1,
        Some(&mut |scratch: &Path, _: &str| {
            assert_eq!(
                std::fs::read_to_string(scratch.join("quarantined_a.txt")).unwrap(),
                "from-a\n"
            );
            assert_eq!(
                std::fs::read_to_string(scratch.join("quarantined_b.txt")).unwrap(),
                "from-b\n"
            );
            Ok(())
        }),
        &mut allow_all,
        |_| crate::sysload::Reading::Value(0),
        2,
        Some(quarantine.path()),
    )
    .expect("detached scratch checkout must resolve quarantined commit");
    assert!(detached.verified);
    assert_eq!(detached.fallback, Some(ScratchFallback::LowDisk));

    drop(quarantine);

    assert_eq!(
        list_packs(),
        packs_before,
        "quarantined scratch checkouts must not migrate any packs into <common>/objects/pack/"
    );
    assert!(
        crate::engine::git_cli::git_text(
            repo,
            &["rev-parse", "--verify", &format!("{q_commit1}^{{commit}}")]
        )
        .is_err(),
        "quarantined commit must remain absent from main ODB after drop"
    );
}

/// Resetting the pooled checkout discards what is in it, so each of the three
/// commands is judged for that checkout and never for the repository.
#[test]
fn the_pooled_checkout_is_reset_under_its_own_name() {
    let (dir, _lane) = lane_fixture();
    let repo = dir.path();
    let head = git(repo, &["rev-parse", "HEAD"]);
    let mut asked: Vec<(String, String)> = Vec::new();
    for _ in 0..2 {
        crate::engine::merge_tree::verify_in_scratch(
            repo,
            &head,
            &mut |_, _| Ok(()),
            &mut |argv: &GateArgv<'_>| {
                let root = argv.root(repo.to_str().unwrap()).unwrap();
                asked.push((argv.join(" "), root.replace('\\', "/")));
                Ok(())
            },
        )
        .unwrap();
    }
    let pool = "/gitpulse/verify-scratch/worktree";
    let [add, clean, read_tree, update_ref] = asked.as_slice() else {
        panic!("{asked:?}");
    };
    assert!(add.0.starts_with("worktree add --detach "), "{add:?}");
    assert!(!add.1.ends_with(pool), "{add:?}");
    for (reset, starts) in [
        (clean, "clean -fdx"),
        (read_tree, "read-tree --reset -u"),
        (update_ref, "update-ref --no-deref HEAD"),
    ] {
        assert!(reset.0.starts_with(starts), "{reset:?}");
        assert!(reset.1.ends_with(pool), "{reset:?}");
    }
}

/// The code a merge is checked with runs in the scratch folder and can put a
/// link to somebody's checkout there. Nothing follows it.
#[cfg(unix)]
#[test]
fn a_link_left_by_the_checked_code_is_not_followed() {
    use crate::engine::merge_tree::verify_in_scratch_with_free_space;
    use crate::sysload::{Reading, LOW_DISK_FLOOR};
    let (dir, lane) = lane_fixture();
    let repo = dir.path();
    let head = git(repo, &["rev-parse", "HEAD"]);
    let unsaved = lane.path().join("unsaved.txt");
    std::fs::write(&unsaved, "unsaved\n").unwrap();
    let lane_head = git(lane.path(), &["rev-parse", "HEAD"]);
    let link = |scratch: &Path| {
        std::fs::rename(scratch, scratch.with_extension("aside")).unwrap();
        std::os::unix::fs::symlink(lane.path(), scratch).unwrap();
    };
    let intact = || {
        assert_eq!(std::fs::read_to_string(&unsaved).unwrap(), "unsaved\n");
        assert_eq!(git(lane.path(), &["rev-parse", "HEAD"]), lane_head);
    };

    // The folder made for one check, removed by force afterwards.
    let mut scratch_was = PathBuf::new();
    let refused = verify_in_scratch_with_free_space(
        repo,
        &head,
        Some(&mut |scratch: &Path, _: &str| {
            scratch_was = scratch.to_path_buf();
            link(scratch);
            Ok(())
        }),
        &mut allow_all,
        |_| Reading::Value(LOW_DISK_FLOOR - 1),
    );
    assert!(
        refused.is_err(),
        "a scratch folder that is left is reported"
    );
    intact();
    std::fs::remove_file(&scratch_was).unwrap();
    std::fs::remove_dir_all(scratch_was.with_extension("aside")).unwrap();

    // The pooled one, cleaned and reset before the next check.
    let plenty = |_: &Path| Reading::Value(u64::MAX);
    let refused = verify_in_scratch_with_free_space(
        repo,
        &head,
        Some(&mut |scratch: &Path, _: &str| {
            link(scratch);
            Ok(())
        }),
        &mut allow_all,
        plenty,
    );
    assert!(refused.is_err(), "the candidate is not what is there now");
    intact();
    verify_in_scratch_with_free_space(
        repo,
        &head,
        Some(&mut |scratch: &Path, _: &str| {
            assert_ne!(
                scratch.canonicalize().unwrap(),
                lane.path().canonicalize().unwrap()
            );
            Ok(())
        }),
        &mut allow_all,
        plenty,
    )
    .unwrap();
    intact();
}

/// Every command of a landing is asked about before the branch moves, the way
/// back included, so no answer can come between the branch and its checkout.
#[test]
fn a_landing_refused_at_any_question_changes_nothing() {
    let (dir, _sibling_dir, sibling, _lane_dir, lane) = sibling_fixture();
    let repo = dir.path();
    let tip = || git(repo, &["rev-parse", "refs/heads/integ"]);
    let before = tip();
    let mut refused_at = 0;
    loop {
        let mut asked = 0;
        let answer = merge(repo, &lane, "integ", false, &mut |_| {
            asked += 1;
            if asked == refused_at + 1 {
                Err("Manvi is gone".into())
            } else {
                Ok(())
            }
        });
        let error = match answer {
            Err(error) => format!("{error:?}"),
            Ok(_) => break,
        };
        assert!(error.contains("Manvi is gone"), "{error}");
        assert!(!error.contains("integ changed while"), "{error}");
        assert_eq!(tip(), before, "refused at {refused_at}");
        assert_eq!(git(&sibling, &["status", "--porcelain"]), "");
        assert!(lane.exists() && branch_exists(repo, "feature-y"));
        refused_at += 1;
    }
    // The branch and back, then the checkout there and back, two lines each.
    assert!(refused_at >= 6, "{refused_at}");
    assert_ne!(tip(), before);
    assert_eq!(git(&sibling, &["status", "--porcelain"]), "");
}

/// Somebody switches a checkout while Manvi is asked: away from the target,
/// where the landing would be staged on another branch, or to it, where the
/// checkout would stay behind.
#[test]
fn a_landing_stops_when_other_checkouts_have_the_target_after_the_question() {
    let (dir, _sibling_dir, sibling, _lane_dir, lane) = sibling_fixture();
    let repo = dir.path();
    let tip = || git(repo, &["rev-parse", "refs/heads/integ"]);
    let before = tip();
    let away: (&Path, &[&str]) = (&sibling, &["switch", "-q", "-c", "elsewhere"]);
    let to: (&Path, &[&str]) = (repo, &["switch", "-q", "integ"]);
    for (checkout, switch) in [away, to] {
        let mut switched = false;
        let error = merge(repo, &lane, "integ", false, &mut |argv| {
            if !switched && argv.contains(&"refs/heads/integ") {
                git(checkout, switch);
                switched = true;
            }
            Ok(())
        })
        .unwrap_err();
        assert!(switched);
        assert!(
            format!("{error:?}").contains("integ changed while"),
            "{error:?}"
        );
        assert_eq!(tip(), before);
        assert_eq!(git(checkout, &["status", "--porcelain"]), "");
        assert!(!checkout.join("y.txt").exists());
        assert!(lane.exists() && branch_exists(repo, "feature-y"));
    }
    assert!(
        merge(repo, &lane, "integ", false, &mut allow_all)
            .unwrap()
            .worktree_removed
    );
    assert!(repo.join("y.txt").exists());
}

/// The gate stops answering as soon as the branch has moved. The landing is
/// whole all the same, only the lane stays, and the retry takes it away.
#[test]
fn a_gate_that_goes_away_after_the_branch_moved_leaves_no_half_landing() {
    let (dir, _sibling_dir, sibling, _lane_dir, lane) = sibling_fixture();
    let repo = dir.path();
    let before = git(repo, &["rev-parse", "refs/heads/integ"]);
    let landed = merge(repo, &lane, "integ", false, &mut |_| {
        if git(repo, &["rev-parse", "refs/heads/integ"]) == before {
            Ok(())
        } else {
            Err("Manvi is gone".into())
        }
    })
    .unwrap();
    assert!(!landed.worktree_removed, "{landed:?}");
    assert_ne!(git(repo, &["rev-parse", "refs/heads/integ"]), before);
    assert_eq!(git(&sibling, &["status", "--porcelain"]), "");
    assert!(sibling.join("y.txt").exists());
    assert!(lane.exists() && branch_exists(repo, "feature-y"));

    let retried = merge(repo, &lane, "integ", false, &mut allow_all).unwrap();
    assert!(retried.worktree_removed, "{retried:?}");
    assert!(!lane.exists() && !branch_exists(repo, "feature-y"));
}

/// The app died between the branch and its checkout. The next commit there
/// would take the landing back, so the retry says so and keeps the lane.
#[test]
fn a_retry_keeps_the_lane_while_the_checkout_is_behind() {
    let (dir, _sibling_dir, sibling, _lane_dir, lane) = sibling_fixture();
    let repo = dir.path();
    git(
        repo,
        &["update-ref", "refs/heads/integ", "refs/heads/feature-y"],
    );

    let refused = merge(repo, &lane, "integ", false, &mut allow_all).unwrap_err();
    let MergeTeardownError::Held { path, message, .. } = refused else {
        panic!("{refused:?}");
    };
    assert!(path.unwrap().ends_with("integ"), "{message}");
    assert!(message.contains("y.txt"), "{message}");
    assert!(lane.exists() && branch_exists(repo, "feature-y"));

    // As the message says. What else is staged there is left alone.
    std::fs::write(sibling.join("mine.txt"), "mine\n").unwrap();
    git(&sibling, &["add", "mine.txt"]);
    let command = "--literal-pathspecs restore --staged --worktree -- y.txt";
    assert!(message.contains(&format!(" {command}`")), "{message}");
    git(&sibling, &command.split(' ').collect::<Vec<_>>());
    assert_eq!(git(&sibling, &["status", "--porcelain"]), "A  mine.txt");
    git(&sibling, &["rm", "-q", "-f", "mine.txt"]);
    let retried = merge(repo, &lane, "integ", false, &mut allow_all).unwrap();
    assert!(retried.worktree_removed, "{retried:?}");
}

/// What a person staged is not mistaken for a checkout that stayed behind.
#[test]
fn staged_work_is_not_a_checkout_left_behind() {
    use crate::engine::left_behind::checkout_left_behind;
    let (dir, _sibling_dir, sibling, _lane_dir, lane) = sibling_fixture();
    let repo = dir.path();
    merge(repo, &lane, "integ", false, &mut allow_all).unwrap();
    let behind = || {
        let tip = git(repo, &["rev-parse", "refs/heads/integ"]);
        checkout_left_behind(repo, "integ", &tip).unwrap()
    };
    assert!(behind().is_none());
    std::fs::write(sibling.join("y.txt"), "mine\n").unwrap();
    git(&sibling, &["add", "y.txt"]);
    assert!(behind().is_none(), "an edit of its own");
    git(&sibling, &["commit", "-q", "-m", "mine"]);
    git(&sibling, &["reset", "-q", "--soft", "HEAD~1"]);
    assert!(behind().is_none(), "a commit taken back to edit it");
    git(&sibling, &["rm", "-q", "-f", "y.txt"]);
    let behind = behind().expect("as it was before the landing");
    assert!(behind.message.contains("y.txt"), "{}", behind.message);
}

/// A step can make the later ones pass by changing the code, and what lands is the
/// candidate as it was. Files that are new are no part of it.
#[test]
fn a_check_that_changes_the_candidate_does_not_pass() {
    let dir = tempfile::tempdir().unwrap();
    init_repo(dir.path());
    let repo = dir.path();
    std::fs::write(repo.join("code.txt"), "as it lands\n").unwrap();
    std::fs::write(repo.join("crlf.txt"), "one\r\n").unwrap();
    git(repo, &["-c", "core.autocrlf=false", "add", "."]);
    git(repo, &["commit", "-q", "-m", "code"]);
    // From here on crlf.txt differs from its commit in every checkout.
    std::fs::write(repo.join(".gitattributes"), "crlf.txt text\n").unwrap();
    git(repo, &["add", ".gitattributes"]);
    git(repo, &["commit", "-q", "-m", "attributes"]);
    let head = git(repo, &["rev-parse", "HEAD"]);

    let rewrite_changed = |scratch: &std::path::Path| {
        std::fs::write(scratch.join("crlf.txt"), "two\r\n").unwrap();
    };
    let new_file = |scratch: &std::path::Path| {
        std::fs::write(scratch.join("report.txt"), "new").unwrap();
    };
    let rewrite = |scratch: &std::path::Path| {
        std::fs::write(scratch.join("code.txt"), "made to pass\n").unwrap();
    };
    let commit = |scratch: &std::path::Path| {
        git(
            scratch,
            &["commit", "-q", "--allow-empty", "--no-verify", "-m", "more"],
        );
    };
    type Step<'a> = &'a dyn Fn(&std::path::Path);
    // Git looks at the text again, and it is still what a checkout writes.
    let write_again = |scratch: &std::path::Path| {
        std::fs::write(scratch.join("crlf.txt"), "one\r\n").unwrap();
    };
    git(repo, &["config", "diff.orderFile", "no-such-file"]);
    let steps: [(Step<'_>, Option<&str>); 5] = [
        (&write_again, None),
        (&new_file, None),
        (&rewrite, Some("would be merged: code.txt). ")),
        (&rewrite_changed, Some("would be merged: crlf.txt). ")),
        (&commit, Some("moved HEAD")),
    ];
    // In the pool, and in the folder that stands in for it when the disk is nearly full.
    let nearly_full: crate::sysload::FreeSpace =
        |_| crate::sysload::Reading::Value(crate::sysload::LOW_DISK_FLOOR - 1);
    for free in [crate::sysload::free_bytes, nearly_full] {
        for (step, refused) in steps {
            let ran = crate::engine::merge_tree::verify_in_scratch_with_free_space(
                repo,
                &head,
                Some(&mut |scratch: &std::path::Path, _: &str| {
                    step(scratch);
                    Ok(())
                }),
                &mut allow_all,
                free,
            );
            match refused {
                None => assert!(ran.unwrap().verified),
                Some(why) => {
                    let Err(crate::engine::merge_tree::IntegrateFailure::CandidateFailed {
                        message,
                        ..
                    }) = ran
                    else {
                        panic!("{why}: it passed, or failed for another reason");
                    };
                    assert!(message.contains(why), "{message}");
                }
            }
        }
    }
}

/// Git escapes such a name and puts it in quotes, and Windows has no such file.
#[cfg(unix)]
#[test]
fn a_file_is_compared_with_a_checkout_whatever_its_name() {
    use crate::engine::merge_tree::{differences, is_as_checked_out};
    let dir = tempfile::tempdir().unwrap();
    init_repo(dir.path());
    let repo = dir.path();
    let names = ["plain.txt", "é.txt", "a\"b.txt", "a\\b.txt", "a\tb.txt"];
    let write = |text: &str| {
        for name in names {
            std::fs::write(repo.join(name), text).unwrap();
        }
    };
    write("one\r\n");
    git(repo, &["-c", "core.autocrlf=false", "add", "."]);
    std::fs::write(repo.join(".gitattributes"), "*.txt text\n").unwrap();
    git(repo, &["add", ".gitattributes"]);
    git(repo, &["commit", "-q", "-m", "files"]);
    let head = git(repo, &["rev-parse", "HEAD"]);
    for (text, same) in [("one\r\n", true), ("two\r\n", false)] {
        write(text);
        let changes = differences(repo, &head, None).unwrap();
        assert_eq!(changes.len(), names.len(), "{changes:?}");
        for change in &changes {
            assert_eq!(
                is_as_checked_out(repo, &head, change, None),
                same,
                "{change}"
            );
        }
    }
}

/// The pool itself does not reach into a submodule. What the last check left there is
/// neither held against the next one nor taken for how that one found it.
#[test]
fn a_check_can_bring_a_submodule_to_the_recorded_commit_and_to_no_other() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, library) = (dir.path().join("repo"), dir.path().join("library"));
    for made in [&repo, &library] {
        std::fs::create_dir(made).unwrap();
        init_repo(made);
    }
    let commits = [1, 2].map(|_| {
        git(&library, &["commit", "-q", "--allow-empty", "-m", "more"]);
        git(&library, &["rev-parse", "HEAD"])
    });
    let ignored = "[submodule \"vendor\"]\n\tpath = vendor\n\turl = ../library\n\tignore = all\n";
    std::fs::write(repo.join(".gitmodules"), ignored).unwrap();
    git(&repo, &["add", ".gitmodules"]);
    let candidates = commits.each_ref().map(|commit| {
        let link = format!("160000,{commit},vendor");
        git(&repo, &["update-index", "--add", "--cacheinfo", &link]);
        git(&repo, &["commit", "-q", "-m", "vendor"]);
        git(&repo, &["rev-parse", "HEAD"])
    });
    let check = |candidate: &str, commit: &str| {
        crate::engine::merge_tree::verify_in_scratch(
            &repo,
            candidate,
            &mut |scratch, _| {
                let vendor = scratch.join("vendor");
                if !vendor.join(".git").exists() {
                    let from = library.to_str().unwrap();
                    git(scratch, &["clone", "-q", from, "vendor"]);
                }
                // As a check runs git: Waylode's own would ask for the clone to be trusted.
                crate::test_support::git_in(&vendor, &["checkout", "-q", "--detach", commit]);
                Ok(())
            },
            &mut allow_all,
        )
    };
    check(&candidates[0], &commits[0]).unwrap();
    check(&candidates[1], &commits[1]).unwrap();
    for _ in 0..2 {
        assert!(check(&candidates[1], &commits[0]).is_err());
    }
    check(&candidates[1], &commits[1]).unwrap();
}
