// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests for tiered worktree locks, canonical lock ordering,
//! background Git maintenance scheduling, and conditional fsmonitor pinning.

mod common;

use common::{run_git, trust_repo};
use std::path::Path;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};
use waylode_lib::engine::git_cli::should_pin_fsmonitor_false;
use waylode_lib::engine::git_writer::{
    repo_mutation_lock, worktree_mutation_lock, IndexAction, LockTier, SecretPolicy,
};
use waylode_lib::engine::maintenance::{
    run_scheduled_maintenance, select_tasks, MaintenanceSkipReason, MaintenanceTask,
    MaintenanceTaskStatus, MaintenanceThresholds,
};
use waylode_lib::engine::{validate_repo, GitWriter};
use waylode_lib::storage::commit_graph;

fn init_trusted_repo() -> tempfile::TempDir {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().expect("tempdir");
    run_git(dir.path(), &["init", "-q", "-b", "main"]);
    run_git(dir.path(), &["config", "user.name", "Test User"]);
    run_git(dir.path(), &["config", "user.email", "test@example.com"]);
    run_git(dir.path(), &["config", "commit.gpgsign", "false"]);
    run_git(dir.path(), &["config", "gc.auto", "6700"]);
    run_git(dir.path(), &["config", "maintenance.auto", "true"]);
    std::fs::write(dir.path().join("README.md"), "init\n").expect("write");
    run_git(dir.path(), &["add", "README.md"]);
    run_git(dir.path(), &["commit", "-q", "-m", "initial"]);
    trust_repo(dir.path());
    dir
}

fn add_linked_worktree(main_dir: &Path, wt_dir: &Path, branch: &str) {
    run_git(
        main_dir,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            branch,
            wt_dir.to_str().unwrap(),
            "main",
        ],
    );
    trust_repo(wt_dir);
}

#[test]
fn linked_worktrees_stage_and_commit_concurrently_while_common_lock_is_held() {
    let main_dir = init_trusted_repo();
    let wt_parent = tempfile::tempdir().expect("wt parent");
    let wt_paths: Vec<std::path::PathBuf> = (0..4)
        .map(|i| {
            let wt = wt_parent.path().join(format!("agent-{i}"));
            add_linked_worktree(main_dir.path(), &wt, &format!("agent/branch-{i}"));
            wt
        })
        .collect();

    let main_canon = validate_repo(main_dir.path().to_str().unwrap()).expect("canon main");
    let common_lock = repo_mutation_lock(&main_canon);
    assert_eq!(common_lock.tier(), LockTier::Common);
    assert!(
        common_lock
            .cross_proc_path()
            .is_some_and(|p| p.ends_with("gitpulse/mutation.lock")),
        "expected mutation.lock path, got {:?}",
        common_lock.cross_proc_path()
    );

    // Hold the common-directory lock across the entire parallel worktree batch,
    // simulating a long-running `fetch` or `add_worktree` on the common store.
    let _common_guard = common_lock.lock().expect("hold common lock");

    let start_barrier = Arc::new(Barrier::new(wt_paths.len()));
    let started = Instant::now();
    let mut handles = Vec::new();

    for (i, wt) in wt_paths.iter().enumerate() {
        let wt_canon = validate_repo(wt.to_str().unwrap()).expect("canon wt");
        let wt_lock = worktree_mutation_lock(&wt_canon);
        assert_eq!(wt_lock.tier(), LockTier::Worktree);
        assert!(
            wt_lock
                .cross_proc_path()
                .is_some_and(|p| p.ends_with("gitpulse/worktree.lock")),
            "expected worktree.lock path, got {:?}",
            wt_lock.cross_proc_path()
        );

        let wt_path = wt.clone();
        let barrier = Arc::clone(&start_barrier);
        handles.push(std::thread::spawn(move || {
            let file_name = format!("work_{i}.txt");
            std::fs::write(wt_path.join(&file_name), format!("agent {i} payload\n"))
                .expect("write file");
            barrier.wait();
            let wt_str = wt_path.to_str().unwrap();
            let (_, staged) = GitWriter::change_index_with(
                wt_str,
                std::slice::from_ref(&file_name),
                IndexAction::Stage,
                |_| Ok(()),
            )
            .expect("stage while common lock is held");
            assert_eq!(staged, 1);
            GitWriter::commit_with_policy(
                wt_str,
                &format!("agent {i} commit"),
                false,
                SecretPolicy::Enforce,
                false,
            )
            .expect("commit while common lock is held");
        }));
    }

    for handle in handles {
        handle.join().expect("worker panicked");
    }

    // All worktree-local operations finished while `_common_guard` was still held!
    let elapsed = started.elapsed();
    assert!(
        elapsed < common::env::coverage_relaxed(Duration::from_secs(30)),
        "worktree-local ops took too long ({elapsed:?})"
    );
    drop(_common_guard);
}

#[test]
fn canonical_lock_order_allows_worktree_before_common_and_panics_on_inversion() {
    let dir = init_trusted_repo();
    let canon = validate_repo(dir.path().to_str().unwrap()).expect("canon");

    // Canonical order: worktree lock first, then common lock -> succeeds.
    {
        let wt_lock = worktree_mutation_lock(&canon);
        let _wt_guard = wt_lock.lock().expect("worktree lock");
        let common_lock = repo_mutation_lock(&canon);
        let _common_guard = common_lock.lock().expect("common lock after worktree lock");
    }

    // Inverted order: common lock first, then worktree lock -> must panic.
    let canon_clone = canon.clone();
    let result = std::panic::catch_unwind(move || {
        let common_lock = repo_mutation_lock(&canon_clone);
        let _common_guard = common_lock.lock().expect("common lock");
        let wt_lock = worktree_mutation_lock(&canon_clone);
        let _wt_guard = wt_lock.lock();
    });
    assert!(
        result.is_err(),
        "acquiring worktree_mutation_lock while holding repo_mutation_lock must panic"
    );
}

#[test]
fn scheduled_maintenance_runs_for_trusted_repo_and_respects_safety_skips() {
    // 1. Trusted repo exceeding loose-object and commit-graph thresholds runs maintenance.
    let trusted = init_trusted_repo();
    let trusted_str = trusted.path().to_str().unwrap();
    let low_thresholds = MaintenanceThresholds {
        min_loose_objects: 1,
        min_loose_refs: 1,
        min_packs_for_repack: 100,
        refresh_commit_graph: true,
        cooldown: Duration::ZERO,
        ..MaintenanceThresholds::default()
    };

    let outcome = run_scheduled_maintenance(trusted_str, low_thresholds).expect("maintenance runs");
    assert_eq!(outcome.skipped, None, "unexpected skip: {outcome:?}");
    assert!(!outcome.cancelled);
    assert!(
        outcome
            .tasks
            .iter()
            .any(|t| t.task == MaintenanceTask::CommitGraph
                && t.status == MaintenanceTaskStatus::Succeeded),
        "expected commit-graph task to succeed: {:?}",
        outcome.tasks
    );
    assert!(
        outcome
            .tasks
            .iter()
            .any(|t| t.task == MaintenanceTask::PackRefs
                && t.status == MaintenanceTaskStatus::Succeeded),
        "expected pack-refs task to succeed: {:?}",
        outcome.tasks
    );

    // Verify commit-graph was actually written on disk.
    let canon = validate_repo(trusted_str).unwrap();
    let private = waylode_lib::engine::resolve_git_dir(&canon).unwrap();
    let common = waylode_lib::engine::git_cli::resolve_git_common_dir(&canon).unwrap();
    let cg = commit_graph::inspect(&canon, &private, &common);
    assert!(
        matches!(
            cg.state,
            commit_graph::CommitGraphState::Present | commit_graph::CommitGraphState::NoBloom
        ),
        "commit-graph should cover HEAD after maintenance, got {:?}",
        cg.state
    );

    // 2. gc.auto=0 is skipped.
    run_git(trusted.path(), &["config", "gc.auto", "0"]);
    let gc_off = run_scheduled_maintenance(trusted_str, low_thresholds).expect("gc.auto=0 check");
    assert_eq!(gc_off.skipped, Some(MaintenanceSkipReason::GcAutoDisabled));
    assert!(gc_off.tasks.is_empty());

    // 3. maintenance.auto=false is skipped.
    run_git(trusted.path(), &["config", "gc.auto", "6700"]);
    run_git(trusted.path(), &["config", "maintenance.auto", "false"]);
    let maint_off = run_scheduled_maintenance(trusted_str, low_thresholds)
        .expect("maintenance.auto=false check");
    assert_eq!(
        maint_off.skipped,
        Some(MaintenanceSkipReason::MaintenanceAutoDisabled)
    );
    assert!(maint_off.tasks.is_empty());

    // 4. Partial clone is skipped.
    run_git(trusted.path(), &["config", "maintenance.auto", "true"]);
    run_git(
        trusted.path(),
        &["config", "extensions.partialClone", "origin"],
    );
    run_git(
        trusted.path(),
        &["config", "remote.origin.promisor", "true"],
    );
    let partial =
        run_scheduled_maintenance(trusted_str, low_thresholds).expect("partial clone check");
    assert_eq!(partial.skipped, Some(MaintenanceSkipReason::PartialClone));
    assert!(partial.tasks.is_empty());

    // 5. Untrusted repository is skipped (do not use `common::run_git`, whose
    //    `init` auto-trusts the fixture).
    let untrusted = tempfile::tempdir().expect("untrusted dir");
    let raw_git = |args: &[&str]| {
        use waylode_lib::procguard::LockedSpawn;
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(untrusted.path())
            .status_locked()
            .expect("raw git");
        assert!(status.success(), "raw git {args:?} failed");
    };
    raw_git(&["init", "-q", "-b", "main"]);
    raw_git(&["config", "user.name", "Test User"]);
    raw_git(&["config", "user.email", "test@example.com"]);
    raw_git(&["config", "commit.gpgsign", "false"]);
    raw_git(&["config", "gc.auto", "6700"]);
    raw_git(&["config", "maintenance.auto", "true"]);
    std::fs::write(untrusted.path().join("a.txt"), "hello\n").unwrap();
    raw_git(&["add", "a.txt"]);
    raw_git(&["commit", "-q", "-m", "init"]);
    let untrusted_out =
        run_scheduled_maintenance(untrusted.path().to_str().unwrap(), low_thresholds)
            .expect("untrusted check");
    assert_eq!(
        untrusted_out.skipped,
        Some(MaintenanceSkipReason::Untrusted)
    );
    assert!(untrusted_out.tasks.is_empty());
}

#[test]
fn scheduled_maintenance_singleflight_deduplicates_concurrent_callers() {
    let trusted = init_trusted_repo();
    let trusted_str = trusted.path().to_str().unwrap().to_string();
    let low_thresholds = MaintenanceThresholds {
        min_loose_objects: 1,
        min_loose_refs: 1,
        min_packs_for_repack: 100,
        refresh_commit_graph: true,
        cooldown: Duration::ZERO,
        ..MaintenanceThresholds::default()
    };

    let barrier = Arc::new(Barrier::new(4));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let repo = trusted_str.clone();
        let b = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            b.wait();
            run_scheduled_maintenance(&repo, low_thresholds).expect("maintenance call")
        }));
    }
    let outcomes: Vec<_> = handles
        .into_iter()
        .map(|h| h.join().expect("thread"))
        .collect();
    assert!(
        outcomes.iter().any(|o| !o.joined && o.skipped.is_none()),
        "at least one caller must execute the maintenance flight: {outcomes:?}"
    );
    for o in &outcomes {
        assert_eq!(o.skipped, None, "unexpected skip: {o:?}");
        assert!(!o.cancelled);
    }
}

#[test]
fn select_tasks_respects_thresholds() {
    let defaults = MaintenanceThresholds::default();
    assert!(select_tasks(10, 1, 5, false, defaults).is_empty());
    assert_eq!(
        select_tasks(10, 1, 5, true, defaults),
        vec![MaintenanceTask::CommitGraph]
    );
    assert_eq!(
        select_tasks(7_000, 1, 300, true, defaults),
        vec![
            MaintenanceTask::CommitGraph,
            MaintenanceTask::LooseObjects,
            MaintenanceTask::IncrementalRepack,
            MaintenanceTask::MultiPackIndex,
            MaintenanceTask::PackRefs,
        ]
    );
}

#[test]
fn fsmonitor_pin_covers_every_git_but_config_and_version() {
    assert!(should_pin_fsmonitor_false(&["status", "-u"]));
    assert!(!should_pin_fsmonitor_false(&["config", "--list"]));
    assert!(!should_pin_fsmonitor_false(&["version"]));
    assert!(!should_pin_fsmonitor_false(&["--version"]));
}
