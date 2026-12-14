//! Interleaved AIMD merge-train and `git replay` stack-restack benchmark.
//!
//! Run with `cargo bench --manifest-path src-tauri/Cargo.toml --bench merge_train`
//! (or `-- --smoke` for 3 bounded rounds).
//!
//! # What this measures
//!
//! 1. **Merge train (10 branches at 0% and 20% conflict rates)**:
//!    Interleaves `LandQueueRegistry` with AIMD batch sizing (`LandQueueConfig::default()`)
//!    against fixed batch sizes (`1`, `4`, `10`) and sequential working-tree
//!    `git merge --no-ff --no-edit` (with `git merge --abort` on conflict).
//!    Reports wall-clock latency (`min`/`p50`/`p95`/`max`), deterministic
//!    `landed_branches`, `conflicted_branches`, and `git_processes` counters,
//!    plus `branches_per_sec`, `quarantine_runs`, and `cas_attempts` metrics.
//!
//! 2. **Stack restacking (5-branch and 10-branch stacks, clean and disjoint-dirty)**:
//!    Interleaves `GitWriter::execute_restack_odb` (`git replay --ref-action=print`
//!    pure-ODB fast path, asserting `OdbRestackOutcome::Applied`) against
//!    sequential `git rebase` (with `--autostash` for disjoint-dirty worktrees).
//!    Reports wall-clock latency, deterministic `restacked_branches`,
//!    `dirty_preserved`, and `git_processes` counters, plus `branches_per_sec`.

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::fixture::{build_repo, count_git_processes, git, Spec};
use common::{interleave, Case, Report, Sample};
use waylode_lib::engine::git_writer::{GitWriter, OdbRestackOutcome};
use waylode_lib::engine::land_queue::{LandError, LandQueueConfig, LandQueueRegistry, LandRequest};
use waylode_lib::procguard::LockedSpawn;

const FULL_ROUNDS: usize = 5;
const FULL_WARMUP: usize = 1;
const MERGE_BRANCHES: usize = 10;

const BASE_SPEC: Spec = Spec {
    files: 24,
    dirs: 4,
    extra_commits: 1,
    touch: 2,
    linked_worktrees: 0,
};

#[derive(Clone, Copy)]
enum MergeStrategy {
    Aimd,
    Fixed(usize),
    SeqGitMerge,
}

impl MergeStrategy {
    fn label(self) -> &'static str {
        match self {
            Self::Aimd => "aimd",
            Self::Fixed(1) => "fixed-1",
            Self::Fixed(4) => "fixed-4",
            Self::Fixed(10) => "fixed-10",
            Self::Fixed(_) => "fixed",
            Self::SeqGitMerge => "seq-git-merge",
        }
    }
}

struct LandFixture {
    _temp: tempfile::TempDir,
    repo: PathBuf,
    branches: Vec<(String, String)>,
}

/// Builds a fresh 10-branch repository outside the timed span.
///
/// When `conflicts > 0`, `conflicts` evenly spaced branches modify
/// `shared_conflict.txt` on the same line that `main` also modifies after the
/// fork point, so those branches deterministically conflict against `main`
/// regardless of landing order while the remaining `MERGE_BRANCHES - conflicts`
/// branches land cleanly.
fn build_land_fixture(conflicts: usize) -> LandFixture {
    let temp = tempfile::tempdir().expect("temp dir for land fixture");
    let repo = build_repo(&temp.path().join("r"), &BASE_SPEC);
    let main_dir = repo.main;

    // Seed shared file before forking branches.
    std::fs::write(main_dir.join("shared_conflict.txt"), "base line\n").expect("write shared");
    git(&main_dir, &["add", "shared_conflict.txt"]);
    git(
        &main_dir,
        &["commit", "-q", "-m", "chore: seed shared file"],
    );
    let fork_oid = git(&main_dir, &["rev-parse", "HEAD"]).trim().to_string();

    // Pick deterministic conflicting branch indices (e.g. 2 and 7 for 20% of 10).
    let is_conflict = |idx: usize| -> bool {
        match conflicts {
            0 => false,
            2 => idx == 2 || idx == 7,
            n => idx < n,
        }
    };

    let mut branches = Vec::with_capacity(MERGE_BRANCHES);
    for idx in 0..MERGE_BRANCHES {
        let name = format!("lane/{idx:02}");
        git(&main_dir, &["checkout", "-q", "-b", &name, &fork_oid]);
        if is_conflict(idx) {
            std::fs::write(
                main_dir.join("shared_conflict.txt"),
                format!("conflicting edit from {name}\n"),
            )
            .expect("write conflicting file");
        } else {
            std::fs::write(
                main_dir.join(format!("lane_{idx:02}.txt")),
                format!("clean payload from {name}\n"),
            )
            .expect("write clean lane file");
        }
        git(&main_dir, &["add", "-A"]);
        git(&main_dir, &["commit", "-q", "-m", &format!("feat: {name}")]);
        let oid = git(&main_dir, &["rev-parse", "HEAD"]).trim().to_string();
        branches.push((name, oid));
    }

    // Advance `main` so conflicting branches deterministically conflict on merge.
    git(&main_dir, &["checkout", "-q", "main"]);
    if conflicts > 0 {
        std::fs::write(
            main_dir.join("shared_conflict.txt"),
            "mainline authoritative line\n",
        )
        .expect("write mainline conflict");
        git(&main_dir, &["add", "shared_conflict.txt"]);
        git(
            &main_dir,
            &["commit", "-q", "-m", "chore: advance main on shared file"],
        );
    }

    LandFixture {
        _temp: temp,
        repo: main_dir,
        branches,
    }
}

struct LandRunResult {
    elapsed: Duration,
    landed: u64,
    conflicted: u64,
    quarantine_runs: usize,
    cas_attempts: usize,
}

fn execute_land_strategy(fixture: &LandFixture, strategy: MergeStrategy) -> LandRunResult {
    match strategy {
        MergeStrategy::Aimd | MergeStrategy::Fixed(_) => {
            let config = match strategy {
                MergeStrategy::Aimd => LandQueueConfig::default(),
                MergeStrategy::Fixed(size) => LandQueueConfig {
                    initial_max_size: size,
                    hard_cap: size,
                    ..LandQueueConfig::default()
                },
                MergeStrategy::SeqGitMerge => unreachable!(),
            };
            let registry = Arc::new(LandQueueRegistry::new(config));
            let requests: Vec<LandRequest> = fixture
                .branches
                .iter()
                .map(|(branch, oid)| {
                    LandRequest::new(&fixture.repo, branch.as_str(), "main", oid.as_str())
                })
                .collect();

            let started = Instant::now();
            let outcomes = registry.submit_batch(requests);
            let elapsed = started.elapsed();
            registry.close();

            let mut landed = 0u64;
            let mut conflicted = 0u64;
            let mut quarantine_runs = 0usize;
            let mut cas_attempts = 0usize;
            for outcome in outcomes {
                match outcome {
                    Ok(ok) => {
                        landed += 1;
                        quarantine_runs = quarantine_runs.max(ok.telemetry.quarantine_runs);
                        cas_attempts = cas_attempts.max(ok.telemetry.cas_attempts);
                    }
                    Err(LandError::Conflict { .. }) => {
                        conflicted += 1;
                    }
                    Err(other) => panic!("unexpected land error ({}): {other:?}", strategy.label()),
                }
            }
            LandRunResult {
                elapsed,
                landed,
                conflicted,
                quarantine_runs,
                cas_attempts,
            }
        }
        MergeStrategy::SeqGitMerge => {
            let started = Instant::now();
            let mut landed = 0u64;
            let mut conflicted = 0u64;
            for (branch, _) in &fixture.branches {
                let output = std::process::Command::new("git")
                    .args(["merge", "--no-ff", "--no-edit", "-q", branch])
                    .current_dir(&fixture.repo)
                    .env_remove("GIT_CONFIG_GLOBAL")
                    .env("GIT_AUTHOR_NAME", "Bench")
                    .env("GIT_AUTHOR_EMAIL", "bench@example.com")
                    .env("GIT_COMMITTER_NAME", "Bench")
                    .env("GIT_COMMITTER_EMAIL", "bench@example.com")
                    .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
                    .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
                    .output_locked()
                    .expect("spawn git merge");
                if output.status.success() {
                    landed += 1;
                } else {
                    conflicted += 1;
                    let abort = std::process::Command::new("git")
                        .args(["merge", "--abort"])
                        .current_dir(&fixture.repo)
                        .env_remove("GIT_CONFIG_GLOBAL")
                        .output_locked()
                        .expect("spawn git merge --abort");
                    assert!(abort.status.success(), "git merge --abort failed");
                }
            }
            let elapsed = started.elapsed();
            LandRunResult {
                elapsed,
                landed,
                conflicted,
                quarantine_runs: 0,
                cas_attempts: 0,
            }
        }
    }
}

struct StackFixture {
    _temp: tempfile::TempDir,
    repo_canon: PathBuf,
    old_base_oid: String,
    branches: Vec<String>,
    dirty_path: Option<PathBuf>,
    dirty_expected: Option<String>,
}

/// Builds a linear `depth`-branch stack off `main`, then advances `main` by 2
/// disjoint commits. When `disjoint_dirty` is true, checks out the top branch
/// and leaves an uncommitted modification on a file disjoint from the stack
/// and `main` advance.
fn build_stack_fixture(depth: usize, disjoint_dirty: bool) -> StackFixture {
    let temp = tempfile::tempdir().expect("temp dir for stack fixture");
    let repo = build_repo(&temp.path().join("s"), &BASE_SPEC);
    let main_dir = repo.main;
    let old_base_oid = git(&main_dir, &["rev-parse", "HEAD"]).trim().to_string();

    let mut branches = Vec::with_capacity(depth);
    for idx in 1..=depth {
        let name = format!("stack/{idx:02}");
        git(&main_dir, &["checkout", "-q", "-b", &name]);
        std::fs::write(
            main_dir.join(format!("stack_{idx:02}.txt")),
            format!("stack layer {idx}\n"),
        )
        .expect("write stack file");
        git(&main_dir, &["add", "-A"]);
        git(&main_dir, &["commit", "-q", "-m", &format!("feat: {name}")]);
        branches.push(name);
    }

    // Advance `main` with 2 disjoint commits.
    git(&main_dir, &["checkout", "-q", "main"]);
    for step in 1..=2 {
        std::fs::write(
            main_dir.join("main_advance.txt"),
            format!("main advance step {step}\n"),
        )
        .expect("write main advance");
        git(&main_dir, &["add", "main_advance.txt"]);
        git(
            &main_dir,
            &["commit", "-q", "-m", &format!("chore: main advance {step}")],
        );
    }

    let top = branches.last().expect("non-empty stack").clone();
    git(&main_dir, &["checkout", "-q", &top]);

    let (dirty_path, dirty_expected) = if disjoint_dirty {
        let path = main_dir.join("d000/f000000.rs");
        let content = "// disjoint uncommitted edit preserved across restack\n".to_string();
        std::fs::write(&path, &content).expect("write disjoint dirty file");
        (Some(path), Some(content))
    } else {
        (None, None)
    };

    let repo_canon = main_dir.canonicalize().expect("canonicalize repo");
    StackFixture {
        _temp: temp,
        repo_canon,
        old_base_oid,
        branches,
        dirty_path,
        dirty_expected,
    }
}

fn verify_stack_restacked(fixture: &StackFixture) -> (u64, u64) {
    let main_oid = git(&fixture.repo_canon, &["rev-parse", "refs/heads/main"])
        .trim()
        .to_string();
    let mut verified = 0u64;
    for branch in &fixture.branches {
        let ok = std::process::Command::new("git")
            .args(["merge-base", "--is-ancestor", &main_oid, branch])
            .current_dir(&fixture.repo_canon)
            .output_locked()
            .expect("spawn merge-base")
            .status
            .success();
        assert!(
            ok,
            "branch {branch} is not descended from main after restack"
        );
        verified += 1;
    }
    let dirty_preserved = match (&fixture.dirty_path, &fixture.dirty_expected) {
        (Some(path), Some(expected)) => {
            let actual = std::fs::read_to_string(path).expect("read dirty file");
            assert_eq!(
                &actual, expected,
                "disjoint dirty edit was lost or corrupted during restack"
            );
            1
        }
        _ => 0,
    };
    (verified, dirty_preserved)
}

fn execute_restack_odb(fixture: &StackFixture) -> Duration {
    let top = fixture.branches.last().expect("non-empty stack");
    let started = Instant::now();
    let outcome =
        GitWriter::execute_restack_odb(&fixture.repo_canon, top, "main", &fixture.old_base_oid)
            .expect("execute_restack_odb");
    let elapsed = started.elapsed();
    match outcome {
        OdbRestackOutcome::Applied { .. } => elapsed,
        OdbRestackOutcome::Fallback { reason } => {
            panic!("execute_restack_odb unexpectedly fell back: {reason}")
        }
    }
}

fn git_counted(cwd: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env_remove("GIT_CONFIG_GLOBAL")
        .env("GIT_AUTHOR_NAME", "Bench")
        .env("GIT_AUTHOR_EMAIL", "bench@example.com")
        .env("GIT_COMMITTER_NAME", "Bench")
        .env("GIT_COMMITTER_EMAIL", "bench@example.com")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .output_locked()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {args:?} failed in {}: {}",
        cwd.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn execute_seq_git_rebase(fixture: &StackFixture, disjoint_dirty: bool) -> Duration {
    let started = Instant::now();
    let mut old_parent = fixture.old_base_oid.clone();
    let mut new_parent = "main".to_string();
    for branch in &fixture.branches {
        let old_branch_oid = git_counted(&fixture.repo_canon, &["rev-parse", branch])
            .trim()
            .to_string();
        let mut args = vec!["rebase", "-q"];
        if disjoint_dirty {
            args.push("--autostash");
        }
        args.extend(["--onto", &new_parent, &old_parent, branch]);
        git_counted(&fixture.repo_canon, &args);
        old_parent = old_branch_oid;
        new_parent = branch.clone();
    }
    started.elapsed()
}

fn count_land_procs(conflicts: usize, strategy: MergeStrategy) -> u64 {
    let fixture = build_land_fixture(conflicts);
    let (_, procs) = count_git_processes(|| execute_land_strategy(&fixture, strategy));
    procs
}

fn count_restack_procs(depth: usize, disjoint_dirty: bool, odb: bool) -> u64 {
    let fixture = build_stack_fixture(depth, disjoint_dirty);
    let (_, procs) = count_git_processes(|| {
        if odb {
            execute_restack_odb(&fixture)
        } else {
            execute_seq_git_rebase(&fixture, disjoint_dirty)
        }
    });
    procs
}

fn main() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let mut report = Report::new("merge_train");
    let rounds = report.opts.samples(FULL_ROUNDS);
    let warmup = report.opts.warmup(FULL_WARMUP);

    report.note(format!(
        "merge_train: {MERGE_BRANCHES} branches at 0% and 20% conflict rates (AIMD vs fixed-1/4/10 vs seq git merge), plus 5-branch and 10-branch stack restacks (execute_restack_odb vs seq git rebase) on clean and disjoint-dirty worktrees"
    ));

    // Part A: 10-branch merge train at 0% and 20% conflict rates.
    for (conflict_pct, conflicts) in [(0usize, 0usize), (20usize, 2usize)] {
        let strategies = [
            MergeStrategy::Aimd,
            MergeStrategy::Fixed(1),
            MergeStrategy::Fixed(4),
            MergeStrategy::Fixed(10),
            MergeStrategy::SeqGitMerge,
        ];
        let mut cases = Vec::with_capacity(strategies.len());
        for strategy in strategies {
            let git_procs = count_land_procs(conflicts, strategy);
            let row_name = format!(
                "land_train {MERGE_BRANCHES}br {conflict_pct}% conflict: {}",
                strategy.label()
            );
            let expected_landed = (MERGE_BRANCHES - conflicts) as u64;
            let expected_conflicted = conflicts as u64;
            cases.push(
                Case::new(row_name, move || {
                    let fixture = build_land_fixture(conflicts);
                    let res = execute_land_strategy(&fixture, strategy);
                    assert_eq!(res.landed, expected_landed, "landed branch count mismatch");
                    assert_eq!(
                        res.conflicted, expected_conflicted,
                        "conflicted branch count mismatch"
                    );
                    let secs = res.elapsed.as_secs_f64().max(1e-9);
                    let mut sample = Sample::default()
                        .elapsed(res.elapsed)
                        .counter("landed_branches", res.landed)
                        .counter("conflicted_branches", res.conflicted)
                        .metric("branches_per_sec", res.landed as f64 / secs);
                    if matches!(strategy, MergeStrategy::SeqGitMerge) {
                        sample = sample.counter("git_processes", git_procs);
                    } else {
                        sample = sample
                            .metric("git_processes", git_procs as f64)
                            .metric("quarantine_runs", res.quarantine_runs as f64)
                            .metric("cas_attempts", res.cas_attempts as f64);
                    }
                    sample
                })
                .ungated(),
            );
        }
        report.extend(interleave(cases, rounds, warmup));
    }

    // Part B: 5-branch and 10-branch stack restacking (clean and disjoint-dirty).
    for depth in [5usize, 10usize] {
        for (state_label, disjoint_dirty) in [("clean", false), ("disjoint-dirty", true)] {
            let odb_procs = count_restack_procs(depth, disjoint_dirty, true);
            let rebase_procs = count_restack_procs(depth, disjoint_dirty, false);

            let odb_name = format!("restack {depth}br {state_label}: odb-replay");
            let rebase_name = format!("restack {depth}br {state_label}: seq-git-rebase");

            let rows = interleave(
                vec![
                    Case::new(odb_name, move || {
                        let fixture = build_stack_fixture(depth, disjoint_dirty);
                        let elapsed = execute_restack_odb(&fixture);
                        let (verified, dirty_preserved) = verify_stack_restacked(&fixture);
                        let secs = elapsed.as_secs_f64().max(1e-9);
                        Sample::default()
                            .elapsed(elapsed)
                            .counter("restacked_branches", verified)
                            .counter("dirty_preserved", dirty_preserved)
                            .counter("git_processes", odb_procs)
                            .metric("branches_per_sec", verified as f64 / secs)
                    })
                    .ungated(),
                    Case::new(rebase_name, move || {
                        let fixture = build_stack_fixture(depth, disjoint_dirty);
                        let elapsed = execute_seq_git_rebase(&fixture, disjoint_dirty);
                        let (verified, dirty_preserved) = verify_stack_restacked(&fixture);
                        let secs = elapsed.as_secs_f64().max(1e-9);
                        Sample::default()
                            .elapsed(elapsed)
                            .counter("restacked_branches", verified)
                            .counter("dirty_preserved", dirty_preserved)
                            .counter("git_processes", rebase_procs)
                            .metric("branches_per_sec", verified as f64 / secs)
                    })
                    .ungated(),
                ],
                rounds,
                warmup,
            );
            report.extend(rows);
        }
    }

    report.finish();
}
