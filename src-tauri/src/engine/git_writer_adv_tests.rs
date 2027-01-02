// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Adversarial checks on the branch-checkout writer: the judged argv versus the
//! argv that runs, option and ref injection, and remote-name mapping.

use super::*;
use crate::test_support::{git_in, git_repo, trust_repo};

/// A clone with `main` checked out and `origin/{main,feature}` fetched.
fn clone_with_remote_feature() -> (tempfile::TempDir, tempfile::TempDir, std::path::PathBuf) {
    let origin = git_repo();
    git_in(
        origin.path(),
        &["commit", "--allow-empty", "-q", "-m", "base"],
    );
    git_in(origin.path(), &["switch", "-q", "-c", "feature"]);
    git_in(
        origin.path(),
        &["commit", "--allow-empty", "-q", "-m", "on feature"],
    );
    git_in(origin.path(), &["switch", "-q", "main"]);
    let parent = tempfile::TempDir::new().unwrap();
    git_in(
        parent.path(),
        &["clone", "-q", origin.path().to_str().unwrap(), "work"],
    );
    let work = parent.path().join("work").canonicalize().unwrap();
    trust_repo(&work);
    (origin, parent, work)
}

fn attached(repo: &std::path::Path) -> Option<String> {
    git_text(repo, &["symbolic-ref", "-q", "HEAD"])
        .ok()
        .and_then(|name| name.trim().strip_prefix("refs/heads/").map(String::from))
}

fn head_oid(repo: &std::path::Path) -> String {
    git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string()
}

fn local_branches(repo: &std::path::Path) -> Vec<String> {
    git_text(repo, &["for-each-ref", "--format=%(refname)", "refs/heads"])
        .unwrap()
        .lines()
        .map(String::from)
        .collect()
}

/// The argv judged by the gate is the argv that runs: a ref that appears
/// between the judging call and the run must make the run refuse, not run a
/// different command than the one that was judged.
#[test]
fn a_ref_created_after_judging_cannot_change_the_argv_that_runs() {
    let (_origin, _parent, work) = clone_with_remote_feature();
    let path = work.to_str().unwrap();
    let judged = GitWriter::checkout_branch_argv(path, "origin/feature").unwrap();
    assert_eq!(
        judged[1..],
        ["switch", "--track", "-c", "feature", "origin/feature"]
    );
    // Between the gate and the run, an unrelated local `feature` appears.
    git_in(&work, &["branch", "feature", "main"]);
    let result = GitWriter::checkout_branch_judged(path, "origin/feature", &judged);
    assert!(
        result.is_err(),
        "a run whose argv would differ from the judged one must refuse"
    );
    assert_eq!(attached(&work).as_deref(), Some("main"));
}

#[test]
fn a_ref_deleted_after_judging_cannot_change_the_argv_that_runs() {
    let (_origin, _parent, work) = clone_with_remote_feature();
    let path = work.to_str().unwrap();
    git_in(&work, &["branch", "feature", "origin/feature"]);
    let judged = GitWriter::checkout_branch_argv(path, "origin/feature").unwrap();
    assert_eq!(judged[1..], ["switch", "feature"]);
    git_in(&work, &["branch", "-D", "feature"]);
    let result = GitWriter::checkout_branch_judged(path, "origin/feature", &judged);
    assert!(result.is_err());
    assert!(!local_branches(&work)
        .iter()
        .any(|b| b == "refs/heads/feature"));
}

#[test]
fn a_judged_argv_that_still_matches_runs() {
    let (_origin, _parent, work) = clone_with_remote_feature();
    let path = work.to_str().unwrap();
    let judged = GitWriter::checkout_branch_argv(path, "origin/feature").unwrap();
    let outcome = GitWriter::checkout_branch_judged(path, "origin/feature", &judged).unwrap();
    assert!(!outcome.detached);
    assert_eq!(attached(&work).as_deref(), Some("feature"));
}

/// Hostile and odd names must never detach HEAD, leave a stray branch named
/// like a revision, or be read as an option.
#[test]
fn hostile_branch_names_never_detach_or_create_stray_branches() {
    let (_origin, _parent, work) = clone_with_remote_feature();
    let path = work.to_str().unwrap();
    let long = "a".repeat(300);
    let names = [
        "-x",
        "--orphan=x",
        "--force",
        "-c",
        "--detach",
        "@",
        "@{-1}",
        "HEAD",
        "..",
        "a..b",
        "refs/heads/main",
        "refs/heads/feature",
        "refs/remotes/origin/feature",
        "heads/main",
        "origin/HEAD",
        "origin",
        "main ",
        "x.lock",
        "origin/feature.lock",
        "\u{fc}ni\u{e7}\u{f6}de",
        "HEAD~1",
        "main^",
        "main~0",
        long.as_str(),
    ];
    let before = local_branches(&work);
    let main_oid = head_oid(&work);
    for name in names {
        let result = GitWriter::checkout_branch(path, name);
        let now = attached(&work);
        assert!(
            now.is_some(),
            "checkout_branch({name:?}) detached HEAD (result {result:?})"
        );
        let after = local_branches(&work);
        let stray: Vec<_> = after.iter().filter(|b| !before.contains(b)).collect();
        assert!(
            stray.is_empty() || stray == ["refs/heads/feature"],
            "checkout_branch({name:?}) created stray branches {stray:?}"
        );
        // Put the repository back for the next probe.
        git_in(&work, &["switch", "-q", "main"]);
        let _ = git_text(&work, &["branch", "-D", "feature"]);
        let _ = git_text(&work, &["branch", "-D", "HEAD"]);
        assert_eq!(head_oid(&work), main_oid);
    }
}

#[test]
fn a_revision_starting_with_a_dash_never_reaches_argv() {
    for rev in ["-x", "--orphan=x", "--force", "-", "--", "-c"] {
        assert!(GitWriter::checkout_detached_argv(rev).is_err(), "{rev}");
    }
}

#[test]
fn checkout_detached_refuses_ranges_and_reflog_grammar() {
    let (_origin, _parent, work) = clone_with_remote_feature();
    let path = work.to_str().unwrap();
    for rev in [
        "a..b",
        "..",
        "HEAD@{1}",
        "main:path",
        "@{-1}",
        "main^{tree}",
    ] {
        assert!(GitWriter::checkout_detached(path, rev).is_err(), "{rev}");
        assert_eq!(attached(&work).as_deref(), Some("main"));
    }
}

/// A remote whose name contains a slash, a remote that prefixes another, and a
/// branch that is named like a remote ref.
#[test]
fn remote_mapping_handles_slashed_and_prefix_remotes() {
    let (origin, _parent, work) = clone_with_remote_feature();
    let path = work.to_str().unwrap();
    let url = origin.path().to_str().unwrap();
    git_in(&work, &["remote", "add", "a/b", url]);
    git_in(&work, &["fetch", "-q", "a/b"]);
    git_in(&work, &["remote", "add", "origin2", url]);
    git_in(&work, &["fetch", "-q", "origin2"]);

    GitWriter::checkout_branch(path, "a/b/feature").unwrap();
    assert_eq!(attached(&work).as_deref(), Some("feature"));
    assert_eq!(
        git_text(&work, &["rev-parse", "--abbrev-ref", "feature@{upstream}"])
            .unwrap()
            .trim(),
        "a/b/feature"
    );
    git_in(&work, &["switch", "-q", "main"]);
    git_in(&work, &["branch", "-D", "feature"]);

    GitWriter::checkout_branch(path, "origin2/feature").unwrap();
    assert_eq!(attached(&work).as_deref(), Some("feature"));
    assert_eq!(
        git_text(&work, &["rev-parse", "--abbrev-ref", "feature@{upstream}"])
            .unwrap()
            .trim(),
        "origin2/feature"
    );
}

/// One case table, shared with the dialog's own test (`planner.test.ts`).
#[derive(serde::Deserialize)]
struct PlanCase {
    plan: Vec<String>,
    accepted: bool,
}

fn plan_cases() -> Vec<PlanCase> {
    serde_json::from_str(include_str!("../../../src/lib/rebase/planCases.json"))
        .expect("planCases.json parses")
}

fn steps_for(plan: &[String]) -> Vec<RebaseStep> {
    plan.iter()
        .enumerate()
        .map(|(index, verb)| RebaseStep {
            commit_id: format!("c{index}"),
            action: match verb.as_str() {
                "Pick" => RebaseActionKind::Pick,
                "Squash" => RebaseActionKind::Squash,
                "Fixup" => RebaseActionKind::Fixup,
                "FixupAmend" => RebaseActionKind::FixupAmend,
                "Drop" => RebaseActionKind::Drop,
                "Reword" => RebaseActionKind::Reword("new subject".into()),
                "Edit" => RebaseActionKind::Edit,
                other => panic!("unknown verb {other}"),
            },
        })
        .collect()
}

#[test]
fn the_backend_validator_matches_the_shared_plan_table() {
    for case in plan_cases() {
        let verdict = validate_rebase_plan(&steps_for(&case.plan));
        assert_eq!(
            verdict.is_ok(),
            case.accepted,
            "{:?}: {verdict:?}",
            case.plan
        );
    }
}

/// The table is only worth sharing if it is what git itself says. Real
/// `git rebase -i`, with a sequence editor that rewrites each todo verb in
/// order, must accept and refuse exactly the plans the table does.
#[cfg(unix)]
#[test]
fn the_shared_plan_table_matches_gits_own_rebase_verdict() {
    use crate::procguard::LockedSpawn;
    let scripts = tempfile::TempDir::new().unwrap();
    let editor = scripts.path().join("seq-editor.sh");
    std::fs::write(
        &editor,
        "#!/bin/sh\nawk -v plan=\"$PLAN\" 'BEGIN{n=split(plan,v,\" \")} /^#/||/^$/{next} {i++; if(i<=n){ $1=v[i]; print }}' \"$1\" > \"$1.new\" && mv \"$1.new\" \"$1\"\n",
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    for case in plan_cases().into_iter().filter(|c| !c.plan.is_empty()) {
        let repo = git_repo();
        git_in(
            repo.path(),
            &["commit", "--allow-empty", "-q", "-m", "base"],
        );
        for index in 0..case.plan.len() {
            std::fs::write(repo.path().join(format!("f{index}")), "x").unwrap();
            git_in(repo.path(), &["add", "."]);
            git_in(repo.path(), &["commit", "-q", "-m", &format!("c{index}")]);
        }
        let verbs: Vec<String> = case.plan.iter().map(|v| v.to_lowercase()).collect();
        let output = std::process::Command::new("git")
            .args(["rebase", "-i", &format!("HEAD~{}", case.plan.len())])
            .current_dir(repo.path())
            .env("GIT_SEQUENCE_EDITOR", &editor)
            .env("GIT_EDITOR", "true")
            .env("PLAN", verbs.join(" "))
            .output_locked()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(
            output.status.success(),
            case.accepted,
            "git's verdict for {:?} disagrees with the table: {text}",
            case.plan
        );
    }
}

/// A remote-tracking ref whose branch part starts with a dash must not become
/// an option once the remote prefix is stripped (`origin/-x` -> `-x`).
#[test]
fn a_dashed_branch_part_of_a_tracking_name_never_becomes_an_option() {
    let (_origin, _parent, work) = clone_with_remote_feature();
    let path = work.to_str().unwrap();
    git_in(
        &work,
        &["update-ref", "refs/remotes/origin/-x", "origin/feature"],
    );
    for name in ["origin/-x", "origin/--orphan=x", "origin/HEAD"] {
        if name != "origin/-x" {
            git_in(
                &work,
                &[
                    "update-ref",
                    &format!("refs/remotes/{name}"),
                    "origin/feature",
                ],
            );
        }
        let argv = GitWriter::checkout_branch_argv(path, name);
        if let Ok(argv) = argv {
            assert!(
                argv[1..]
                    .iter()
                    .skip(1)
                    .all(|a| !a.starts_with('-')
                        || ["--track", "-c", "--guess"].contains(&a.as_str())),
                "{name}: option-shaped argument in {argv:?}"
            );
        }
        let _ = GitWriter::checkout_branch(path, name);
        assert_eq!(attached(&work).as_deref(), Some("main"), "{name}");
        assert_eq!(local_branches(&work), ["refs/heads/main"], "{name}");
    }
}

/// Remotes `a` and `a/b` both own `refs/remotes/a/b/x` by name; the writer
/// cannot tell which branch that is, so it refuses rather than guess.
#[test]
fn a_tracking_name_two_configured_remotes_could_own_is_refused() {
    let (origin, _parent, work) = clone_with_remote_feature();
    let path = work.to_str().unwrap();
    let url = origin.path().to_str().unwrap();
    // `git remote add` refuses overlapping names; hand-edited config does not.
    git_in(&work, &["config", "remote.a.url", url]);
    git_in(&work, &["config", "remote.a/b.url", url]);
    git_in(
        &work,
        &["update-ref", "refs/remotes/a/b/x", "origin/feature"],
    );
    let result = GitWriter::checkout_branch(path, "a/b/x");
    assert!(
        result.is_err(),
        "ambiguous owner must be refused: {result:?}"
    );
    assert_eq!(attached(&work).as_deref(), Some("main"));
    assert!(!local_branches(&work).iter().any(|b| b.ends_with("/x")));
}

/// The remote list must be read fresh for a decision that creates a branch:
/// a remote added after a cached read is still a remote.
#[test]
fn a_remote_added_after_a_cached_config_read_is_still_a_remote() {
    let (origin, _parent, work) = clone_with_remote_feature();
    let path = work.to_str().unwrap();
    let _warm = crate::engine::git_reader::configured_remote_names(&work);
    git_in(
        &work,
        &["remote", "add", "a/b", origin.path().to_str().unwrap()],
    );
    git_in(&work, &["fetch", "-q", "a/b"]);
    GitWriter::checkout_branch(path, "a/b/feature").unwrap();
    assert_eq!(attached(&work).as_deref(), Some("feature"));
}

/// A remote that is not configured but still has refs under `refs/remotes/`
/// (a deleted remote, a hand-made ref). The first-slash fallback must not
/// switch to an unrelated local branch that happens to carry the tail's name.
#[test]
fn an_unconfigured_remote_namespace_never_switches_to_a_lookalike_local_branch() {
    let (_origin, _parent, work) = clone_with_remote_feature();
    let path = work.to_str().unwrap();
    // refs/remotes/gone/team/x -- no remote "gone" is configured.
    git_in(
        &work,
        &["update-ref", "refs/remotes/gone/team/x", "origin/feature"],
    );
    // A local branch whose name equals the tail after the first slash.
    git_in(&work, &["branch", "team/x", "main"]);
    let result = GitWriter::checkout_branch(path, "gone/team/x");
    // Whatever it does, it must not silently land on the unrelated `team/x`
    // (which does not track gone/team/x) and call that the remote's branch.
    assert!(
        attached(&work).as_deref() != Some("team/x") || result.is_err(),
        "silently switched to the unrelated local branch team/x: {result:?}"
    );
}

/// A local branch of the same name that tracks a different upstream is not the
/// local twin of the remote row that was clicked.
#[test]
fn a_local_branch_tracking_a_different_remote_is_not_silently_taken_for_the_twin() {
    let (origin, _parent, work) = clone_with_remote_feature();
    let path = work.to_str().unwrap();
    git_in(
        &work,
        &["remote", "add", "upstream", origin.path().to_str().unwrap()],
    );
    git_in(&work, &["fetch", "-q", "upstream"]);
    git_in(&work, &["branch", "--track", "feature", "upstream/feature"]);
    let result = GitWriter::checkout_branch(path, "origin/feature");
    assert!(
        result.is_err() || attached(&work).as_deref() != Some("feature"),
        "origin/feature was answered by a `feature` that tracks upstream/feature"
    );
}

/// Attacks on the destination folders `move_path` creates and removes.
mod move_path_folder_attacks {
    use super::*;

    fn repo() -> tempfile::TempDir {
        let dir = git_repo();
        std::fs::write(dir.path().join("t.txt"), "x\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-qm", "base"]);
        dir
    }

    fn mv<G: FnOnce(&MovePlan) -> Result<(), CommandError>>(
        dir: &tempfile::TempDir,
        to: &str,
        gate: G,
    ) -> Result<MovePlan, CommandError> {
        GitWriter::move_path(dir.path().to_str().unwrap(), "t.txt", to, gate)
    }

    #[test]
    fn a_destination_folder_created_by_a_neighbour_after_the_plan_does_not_fail_the_move() {
        let dir = repo();
        let a = dir.path().join("a");
        let result = mv(&dir, "a/t.txt", |_| {
            std::fs::create_dir(&a).unwrap();
            Ok(())
        });
        assert!(
            result.is_ok(),
            "old create_dir_all tolerated this: {result:?}"
        );
        assert!(dir.path().join("a/t.txt").exists());
    }

    #[test]
    fn a_nested_folder_created_by_a_neighbour_after_the_plan_does_not_fail_the_move() {
        let dir = repo();
        let ab = dir.path().join("a/b");
        let result = mv(&dir, "a/b/c/t.txt", |_| {
            std::fs::create_dir_all(&ab).unwrap();
            Ok(())
        });
        assert!(result.is_ok(), "{result:?}");
        assert!(dir.path().join("a/b/c/t.txt").exists());
    }

    #[test]
    fn a_failed_move_after_a_neighbour_made_the_folder_does_not_remove_it() {
        let dir = repo();
        let a = dir.path().join("a");
        let lock = dir.path().join(".git/index.lock");
        let result = mv(&dir, "a/t.txt", |_| {
            std::fs::create_dir(&a).unwrap();
            std::fs::write(&lock, "").unwrap();
            Ok(())
        });
        std::fs::remove_file(&lock).ok();
        assert!(result.is_err());
        assert!(a.is_dir(), "a folder this call did not create was removed");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_destination_folder_never_creates_or_leaves_anything_outside_the_repo() {
        let dir = repo();
        let outside = tempfile::TempDir::new().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        let result = mv(&dir, "link/b/t.txt", |_| Ok(()));
        let escaped: Vec<_> = std::fs::read_dir(outside.path())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        assert!(
            escaped.is_empty(),
            "BREAK: move_path wrote outside the repo through a symlink: {escaped:?}; result {result:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_move_through_a_symlinked_folder_leaves_the_outside_directory_as_it_was() {
        let dir = repo();
        let outside = tempfile::TempDir::new().unwrap();
        std::fs::write(outside.path().join("keep.txt"), "k").unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        let lock = dir.path().join(".git/index.lock");
        let result = mv(&dir, "link/b/t.txt", |_| {
            std::fs::write(&lock, "").unwrap();
            Ok(())
        });
        std::fs::remove_file(&lock).ok();
        assert!(result.is_err());
        let names: Vec<_> = std::fs::read_dir(outside.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names.len(), 1, "BREAK: outside dir changed: {names:?}");
        assert!(std::fs::symlink_metadata(dir.path().join("link"))
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn a_folder_that_gains_content_before_the_failure_survives() {
        let dir = repo();
        let lock = dir.path().join(".git/index.lock");
        let watched = dir.path().join("a/b");
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let wrote = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let handle = {
            let (stop, wrote, watched) = (stop.clone(), wrote.clone(), watched.clone());
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                    if std::fs::write(watched.join("late.txt"), "late").is_ok() {
                        wrote.store(true, std::sync::atomic::Ordering::SeqCst);
                        return;
                    }
                }
            })
        };
        let result = mv(&dir, "a/b/t.txt", |_| {
            std::fs::write(&lock, "").unwrap();
            Ok(())
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !wrote.load(std::sync::atomic::Ordering::SeqCst)
            && std::time::Instant::now() < deadline
        {
            std::thread::yield_now();
        }
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        handle.join().unwrap();
        std::fs::remove_file(&lock).ok();
        assert!(result.is_err());
        assert!(
            wrote.load(std::sync::atomic::Ordering::SeqCst),
            "inconclusive: the writer never won the race"
        );
        let late = std::fs::read_to_string(watched.join("late.txt"));
        assert_eq!(
            late.as_deref().ok(),
            Some("late"),
            "content written meanwhile was lost"
        );
    }

    #[test]
    fn a_failed_untracked_rename_removes_only_the_folders_it_made() {
        let dir = repo();
        std::fs::write(dir.path().join("u.txt"), "u").unwrap();
        std::fs::create_dir(dir.path().join("a")).unwrap();
        // The destination's folder is a file: creation fails midway.
        std::fs::write(dir.path().join("a/b"), "file").unwrap();
        let result =
            GitWriter::move_path(dir.path().to_str().unwrap(), "u.txt", "a/b/c/u.txt", |_| {
                Ok(())
            });
        assert!(result.is_err());
        assert!(dir.path().join("a").is_dir());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a/b")).unwrap(),
            "file"
        );
        assert!(dir.path().join("u.txt").exists());
    }
}
