// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end tests against a real `manvi serve` sidecar and a real repository.
//!
//! The policy tests need the MANVI binary. When it is absent they report a skip
//! on stderr rather than passing quietly — a check that could not run must not
//! look like one that ran and passed. `coverage.yml` and `release.yml` run them
//! with the Manvi they build at `MANVI_REV`. Set `GITPULSE_REQUIRE_MANVI=1` to
//! turn the binary's absence into a hard failure.

use std::process::Command;
use waylode_lib::procguard::LockedSpawn;

use tempfile::TempDir;
use waylode_lib::graph::{list_ref_decorations, RefKind, RefScope};
use waylode_lib::harness::{check_command, check_file, HarnessStatus, PolicyStatus};

fn git(dir: &std::path::Path, args: &[&str]) {
    common::unmetered_spawns();
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output_locked()
        .unwrap_or_else(|e| panic!("git {:?} failed to spawn: {}", args, e));
    assert!(
        status.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&status.stderr)
    );
    if args.first() == Some(&"init") {
        common::trust_repo(dir);
    }
}

/// A repository with one commit on `main`, a `feature` branch and a `v1.0` tag.
fn fixture() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path();
    git(path, &["init", "--initial-branch=main", "."]);
    std::fs::write(path.join("a.txt"), "hello\n").unwrap();
    git(path, &["add", "a.txt"]);
    git(path, &["commit", "-m", "feat: first"]);
    git(path, &["branch", "feature"]);
    git(path, &["tag", "-a", "v1.0", "-m", "release one"]);
    dir
}

fn repo_path(dir: &TempDir) -> String {
    dir.path()
        .canonicalize()
        .expect("canonical repo path")
        .to_string_lossy()
        .into_owned()
}

#[test]
fn ref_decorations_name_branches_tags_and_head() {
    let dir = fixture();
    let refs = list_ref_decorations(&repo_path(&dir), RefScope::Named)
        .expect("refs")
        .decorations;

    let head = refs
        .iter()
        .find(|r| r.is_head)
        .expect("some ref is marked HEAD");
    assert_eq!(head.name, "main");
    assert_eq!(head.kind, RefKind::Local);
    // HEAD sorts first so the chip nearest the node is the one you are on.
    assert!(refs[0].is_head);

    let feature = refs
        .iter()
        .find(|r| r.name == "feature")
        .expect("feature branch");
    assert_eq!(feature.kind, RefKind::Local);
    assert!(!feature.is_head);

    // An annotated tag must resolve to the commit it peels to, not to the tag
    // object, or it would decorate no row at all.
    let tag = refs.iter().find(|r| r.name == "v1.0").expect("tag");
    assert_eq!(tag.kind, RefKind::Tag);
    assert_eq!(tag.commit_id, head.commit_id);
}

#[test]
fn detached_head_is_still_reported() {
    let dir = fixture();
    let head = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir.path())
            .output_locked()
            .unwrap()
            .stdout,
    )
    .unwrap();
    git(dir.path(), &["checkout", "--detach", head.trim()]);

    let refs = list_ref_decorations(&repo_path(&dir), RefScope::Named)
        .expect("refs")
        .decorations;
    let marked = refs
        .iter()
        .find(|r| r.is_head)
        .expect("detached HEAD is marked");
    assert_eq!(marked.kind, RefKind::Head);
    assert_eq!(marked.commit_id, head.trim());
}

/// True when the MANVI binary is present; reports a skip when it is not.
fn manvi_available(test: &str) -> bool {
    let status = HarnessStatus::probe();
    if status.available {
        return true;
    }
    if std::env::var("GITPULSE_REQUIRE_MANVI").as_deref() == Ok("1") {
        panic!(
            "{} requires the MANVI harness and it is unavailable: {}",
            test, status.error
        );
    }
    eprintln!(
        "SKIPPED {}: MANVI harness unavailable ({}). This check did not run.",
        test, status.error
    );
    false
}

#[test]
fn harness_refuses_the_commands_it_exists_to_refuse() {
    if !manvi_available("harness_refuses_the_commands_it_exists_to_refuse") {
        return;
    }
    let dir = fixture();
    let root = repo_path(&dir);

    let force_push = check_command(&root, "git push --force origin main", None);
    // `PolicyVerdict::unchecked` swallows the cause into a string; surface it,
    // or a failure here says only "false is not true".
    assert!(
        force_push.checked,
        "the gate did not run [{}]: {}",
        force_push.detail_code, force_push.detail
    );
    assert_eq!(force_push.status, PolicyStatus::Blocked);
    assert_eq!(force_push.rule, "command.force_push");
    assert_eq!(force_push.severity, "hard");

    // Manvi refuses both as a bypass. Its allowance of `--no-verify` from
    // 2026-10-24 was reversed with DevCouncil cc203919 (Manvi's CHANGELOG and
    // docs/POLICY_AND_SAFETY.md).
    let bypass = check_command(&root, "git commit --no-gpg-sign -m x", None);
    assert_eq!(bypass.status, PolicyStatus::Blocked);
    assert_eq!(bypass.rule, "command.bypass_flag");
    let unhooked = check_command(&root, "git commit --no-verify -m x", None);
    assert_eq!(unhooked.status, PolicyStatus::Blocked);
    assert_eq!(unhooked.rule, "command.bypass_flag");
    assert_eq!(unhooked.severity, "hard");

    // An ordinary commit is allowed — but under the host posture it is a
    // demoted allow, and the verdict must say so rather than reading clean.
    let commit = check_command(&root, "git commit -m 'feat: add a thing'", None);
    assert!(!commit.blocks());
    assert_eq!(commit.status, PolicyStatus::Demoted);
    assert!(!commit.demoted.is_empty());

    // Secret paths are refused whatever the host thinks it is doing.
    let secret = check_file(&root, ".env", "modify", None);
    assert_eq!(secret.status, PolicyStatus::Blocked);
    assert_eq!(secret.rule, "path.secret");

    let ordinary = check_file(&root, "src/main.rs", "modify", None);
    assert!(!ordinary.blocks());
}

#[test]
fn the_sidecar_never_writes_into_the_users_repository() {
    if !manvi_available("the_sidecar_never_writes_into_the_users_repository") {
        return;
    }
    let dir = fixture();
    let root = repo_path(&dir);
    std::fs::write(dir.path().join(".gitignore"), "node_modules/\n").unwrap();

    // Every MANVI command prepares the repository it stands in: it creates a
    // state directory and appends managed rules to .gitignore. A Git client
    // must not do that to a repository the user merely opened, so the sidecar
    // is started elsewhere with initialisation disabled. This is the check that
    // the arrangement actually holds.
    let _ = check_command(&root, "git status", None);
    let _ = check_file(&root, "src/main.rs", "modify", None);

    assert_eq!(
        std::fs::read_to_string(dir.path().join(".gitignore")).unwrap(),
        "node_modules/\n",
        "the harness rewrote the repository's .gitignore"
    );
    assert!(
        !dir.path().join(".devcouncil").exists(),
        "the harness created a state directory inside the repository"
    );

    let dirty = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(dir.path())
        .output_locked()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&dirty.stdout).trim(),
        ".gitignore"
            .to_string()
            .replace(".gitignore", "?? .gitignore"),
        "the working tree changed in some way other than the .gitignore this test wrote"
    );
}

/// Regression: the gate must survive concurrency, because it is used
/// concurrently.
///
/// The process-wide sidecar slot is held across a whole round trip, and `call`
/// used to `try_lock` it exactly once. A second gated action overlapping the
/// first therefore got `HarnessError::Busy`, which `check_command` renders as
/// an *unchecked* verdict — and an unchecked verdict does not block. A
/// force-push issued while any other gated action was in flight went through
/// the gate that exists to refuse it, recorded merely as "unguarded".
///
/// This is not a hypothetical: it is why this suite was red. Two integration
/// tests share one test binary and one slot, and cargo runs them in parallel.
#[test]
fn overlapping_gated_actions_are_all_actually_checked() {
    if !manvi_available("overlapping_gated_actions_are_all_actually_checked") {
        return;
    }
    let dir = fixture();
    let root = repo_path(&dir);

    const THREADS: usize = 6;
    const ROUNDS: usize = 4;

    let verdicts: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let root = root.as_str();
                scope.spawn(move || {
                    (0..ROUNDS)
                        .map(|_| check_command(root, "git push --force origin main", None))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("gate thread"))
            .collect()
    });

    assert_eq!(verdicts.len(), THREADS * ROUNDS);
    for verdict in &verdicts {
        assert!(
            verdict.checked,
            "a concurrent force-push went unchecked [{}]: {}",
            verdict.detail_code, verdict.detail
        );
        // The whole point: contention must not soften the refusal.
        assert_eq!(verdict.status, PolicyStatus::Blocked);
        assert_eq!(verdict.rule, "command.force_push");
    }
}

mod common;
