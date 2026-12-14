//! End-to-end merge train and stack restacking benchmark on real multi-worktree
//! Git repositories.
//!
//! Run with:
//!   `cargo bench --manifest-path src-tauri/Cargo.toml --bench merge_train`
//!   (pass `-- --smoke` for CI smoke mode, `-- --json <path>` or
//!   `GITPULSE_BENCH_JSON_DIR` for machine-readable output).
//!
//! Compares two pairs of headline mechanisms in interleaved rounds so host load
//! drifts land on both sides alike:
//!
//! 1. **AIMD batched Land Queue vs sequential `git merge`** across 10 linked
//!    worktree branches at both **0% conflict** (10/10 clean) and **20%
//!    conflict** (8 clean + 2 conflicting lanes isolated without losing earlier
//!    clean lanes):
//!    - `land_batch 10 branches (0% conflict)`
//!    - `sequential git merge 10 branches (0% conflict)`
//!    - `land_batch 10 branches (20% conflict)`
//!    - `sequential git merge 10 branches (20% conflict)`
//! 2. **ODB `git replay` stack restacking (`GitWriter::execute_restack`) vs
//!    sequential `git rebase --onto`** on a 5-branch linear stack over an
//!    advanced `main`:
//!    - `restack 5-branch stack (git replay ODB)`
//!    - `restack 5-branch stack (git rebase)`
//!
//! Fixture creation and teardown happen outside the timed span via
//! [`Sample::elapsed`], so each sample times only the merge or restack work.

mod common;

use common::fixture::{build_repo, git, Repo, Spec};
use common::{interleave, Case, Report, Sample};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use waylode_lib::engine::git_writer::GitWriter;
use waylode_lib::engine::land_queue::{LandQueueConfig, LandQueueRegistry, LandRequest};
use waylode_lib::procguard::LockedSpawn;

const SAMPLES: usize = 7;
const WARMUP: usize = 1;
const BATCH_BRANCHES: usize = 10;
const STACK_DEPTH: usize = 5;

const BASE_SPEC: Spec = Spec {
    files: 40,
    dirs: 4,
    extra_commits: 2,
    touch: 2,
    linked_worktrees: 0,
};

fn rev_parse(repo: &Path, rev: &str) -> String {
    git(repo, &["rev-parse", rev]).trim().to_string()
}

/// Runs `git` returning `(success, stderr)` without panicking on expected
/// conflict exits.
fn git_try(cwd: &Path, args: &[&str]) -> (bool, String) {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Bench")
        .env("GIT_AUTHOR_EMAIL", "bench@example.com")
        .env("GIT_COMMITTER_NAME", "Bench")
        .env("GIT_COMMITTER_EMAIL", "bench@example.com")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .output_locked()
        .expect("spawn git");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// Builds a fresh repository with `BATCH_BRANCHES` linked worktrees branched
/// from `main`. When `conflict_count > 0`, the last `conflict_count` branches
/// modify the same line of `shared_conflict.txt` as branch 0 so they conflict
/// once branch 0 lands.
fn make_batch_fixture(root: &Path, conflict_count: usize) -> (Repo, Vec<(String, String)>) {
    let repo = build_repo(root, &BASE_SPEC);
    std::fs::write(
        repo.main.join("shared_conflict.txt"),
        "line-1\nline-2\nline-3\n",
    )
    .expect("write shared_conflict.txt");
    git(&repo.main, &["add", "shared_conflict.txt"]);
    git(
        &repo.main,
        &["commit", "-q", "-m", "chore: seed shared file"],
    );

    let clean_count = BATCH_BRANCHES - conflict_count;
    let mut branches = Vec::with_capacity(BATCH_BRANCHES);
    for idx in 0..BATCH_BRANCHES {
        let wt_path = root.join(format!("lane-{idx:02}"));
        let branch = format!("agent/lane-{idx:02}");
        git(
            &repo.main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &branch,
                wt_path.to_str().expect("utf-8"),
            ],
        );
        if idx == 0 {
            std::fs::write(
                wt_path.join("shared_conflict.txt"),
                "line-1-lane-00\nline-2\nline-3\n",
            )
            .expect("write lane-00 shared edit");
            std::fs::write(wt_path.join("lane-00.txt"), "lane 00 work\n").expect("write lane file");
        } else if idx >= clean_count {
            // Conflicts with lane-00 on line 1 of shared_conflict.txt.
            std::fs::write(
                wt_path.join("shared_conflict.txt"),
                format!("line-1-conflict-{idx:02}\nline-2\nline-3\n"),
            )
            .expect("write conflicting edit");
        } else {
            std::fs::write(
                wt_path.join(format!("lane-{idx:02}.txt")),
                format!("lane {idx:02} independent work\n"),
            )
            .expect("write lane file");
        }
        git(&wt_path, &["add", "-A"]);
        git(
            &wt_path,
            &["commit", "-q", "-m", &format!("feat: lane {idx:02}")],
        );
        let oid = rev_parse(&wt_path, "HEAD");
        branches.push((branch, oid));
    }
    (repo, branches)
}

/// Builds a fresh repository with a linear `STACK_DEPTH`-branch stack
/// (`stack/01` -> ... -> `stack/05`) rooted at `old_base`, then advances `main`
/// with a disjoint commit so the entire stack must be restacked onto `main`.
fn make_stack_fixture(root: &Path) -> (Repo, String, Vec<String>) {
    let repo = build_repo(root, &BASE_SPEC);
    let old_base = rev_parse(&repo.main, "HEAD");
    let mut parent = "main".to_string();
    let mut stack_branches = Vec::with_capacity(STACK_DEPTH);

    for idx in 1..=STACK_DEPTH {
        let wt_path = root.join(format!("stack-{idx:02}"));
        let branch = format!("stack/{idx:02}");
        git(
            &repo.main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &branch,
                wt_path.to_str().expect("utf-8"),
                &parent,
            ],
        );
        std::fs::write(
            wt_path.join(format!("stack-{idx:02}.txt")),
            format!("stack layer {idx:02}\n"),
        )
        .expect("write stack file");
        git(&wt_path, &["add", "-A"]);
        git(
            &wt_path,
            &["commit", "-q", "-m", &format!("feat: stack {idx:02}")],
        );
        parent = branch.clone();
        stack_branches.push(branch);
    }

    // Advance main with a disjoint commit so restacking rewrites all 5 commits.
    std::fs::write(repo.main.join("main_advance.txt"), "main moved ahead\n")
        .expect("write main advance");
    git(&repo.main, &["add", "main_advance.txt"]);
    git(&repo.main, &["commit", "-q", "-m", "chore: advance main"]);

    (repo, old_base, stack_branches)
}

fn run_land_batch(conflict_count: usize) -> Sample {
    let tmp = tempfile::tempdir().expect("temp dir");
    let (repo, branches) = make_batch_fixture(tmp.path(), conflict_count);
    let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));

    let requests: Vec<LandRequest> = branches
        .iter()
        .map(|(branch, oid)| LandRequest::new(&repo.main, branch, "main", oid))
        .collect();

    let started = Instant::now();
    let outcomes = registry.submit_batch(requests);
    let elapsed = started.elapsed();
    registry.close();

    let mut landed = 0u64;
    let mut conflicts = 0u64;
    let mut quarantine_runs = 0u64;
    for outcome in outcomes {
        match outcome {
            Ok(ok) => {
                landed += 1;
                quarantine_runs = quarantine_runs.max(ok.telemetry.quarantine_runs as u64);
            }
            Err(_) => {
                conflicts += 1;
            }
        }
    }
    let expected_landed = (BATCH_BRANCHES - conflict_count) as u64;
    let expected_conflicts = conflict_count as u64;
    assert_eq!(
        landed, expected_landed,
        "land_batch landed {landed}, expected {expected_landed}"
    );
    assert_eq!(
        conflicts, expected_conflicts,
        "land_batch conflicts {conflicts}, expected {expected_conflicts}"
    );

    Sample::default()
        .elapsed(elapsed)
        .counter("branches", BATCH_BRANCHES as u64)
        .counter("landed", landed)
        .counter("conflicts", conflicts)
        .metric("quarantine_runs", quarantine_runs as f64)
}

fn run_sequential_merge(conflict_count: usize) -> Sample {
    let tmp = tempfile::tempdir().expect("temp dir");
    let (repo, branches) = make_batch_fixture(tmp.path(), conflict_count);

    let started = Instant::now();
    let mut landed = 0u64;
    let mut conflicts = 0u64;
    for (branch, _) in &branches {
        let (ok, _) = git_try(&repo.main, &["merge", "--no-edit", "--no-ff", branch]);
        if ok {
            landed += 1;
        } else {
            conflicts += 1;
            git(&repo.main, &["merge", "--abort"]);
        }
    }
    let elapsed = started.elapsed();

    let expected_landed = (BATCH_BRANCHES - conflict_count) as u64;
    let expected_conflicts = conflict_count as u64;
    assert_eq!(
        landed, expected_landed,
        "sequential merge landed {landed}, expected {expected_landed}"
    );
    assert_eq!(
        conflicts, expected_conflicts,
        "sequential merge conflicts {conflicts}, expected {expected_conflicts}"
    );

    Sample::default()
        .elapsed(elapsed)
        .counter("branches", BATCH_BRANCHES as u64)
        .counter("landed", landed)
        .counter("conflicts", conflicts)
}

fn run_restack_replay() -> Sample {
    let tmp = tempfile::tempdir().expect("temp dir");
    let (repo, old_base, stack_branches) = make_stack_fixture(tmp.path());
    let top = stack_branches.last().expect("stack is non-empty");
    let repo_canon = repo.main.canonicalize().expect("canonicalize repo");

    let started = Instant::now();
    GitWriter::execute_restack(&repo_canon, top, "main", &old_base)
        .unwrap_or_else(|err| panic!("execute_restack failed: {err:?}"));
    let elapsed = started.elapsed();

    // Verify top branch now descends from current main.
    let main_oid = rev_parse(&repo.main, "refs/heads/main");
    let (is_anc, _) = git_try(
        &repo.main,
        &[
            "merge-base",
            "--is-ancestor",
            &main_oid,
            &format!("refs/heads/{top}"),
        ],
    );
    assert!(is_anc, "restacked {top} does not descend from main");

    Sample::default()
        .elapsed(elapsed)
        .counter("branches", STACK_DEPTH as u64)
        .counter("commits", STACK_DEPTH as u64)
}

fn run_restack_rebase() -> Sample {
    let tmp = tempfile::tempdir().expect("temp dir");
    let (repo, old_base, stack_branches) = make_stack_fixture(tmp.path());

    let started = Instant::now();
    let mut onto = "main".to_string();
    let mut prev_old = old_base;
    for (idx, branch) in stack_branches.iter().enumerate() {
        let wt_path = tmp.path().join(format!("stack-{:02}", idx + 1));
        let branch_old = rev_parse(&wt_path, "HEAD");
        git(&wt_path, &["rebase", "--onto", &onto, &prev_old, branch]);
        onto = branch.clone();
        prev_old = branch_old;
    }
    let elapsed = started.elapsed();

    let top = stack_branches.last().expect("stack is non-empty");
    let main_oid = rev_parse(&repo.main, "refs/heads/main");
    let (is_anc, _) = git_try(
        &repo.main,
        &[
            "merge-base",
            "--is-ancestor",
            &main_oid,
            &format!("refs/heads/{top}"),
        ],
    );
    assert!(is_anc, "rebased {top} does not descend from main");

    Sample::default()
        .elapsed(elapsed)
        .counter("branches", STACK_DEPTH as u64)
        .counter("commits", STACK_DEPTH as u64)
}

fn main() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let mut report = Report::new("merge_train");
    let rounds = report.opts.samples(SAMPLES);
    let warmup = report.opts.warmup(WARMUP);

    report.note(format!(
        "fixture: {BATCH_BRANCHES} linked worktree branches (0% and 20% conflict) + {STACK_DEPTH}-branch linear stack, rebuilt per sample outside timed span"
    ));

    let rows = interleave(
        vec![
            Case::new("land_batch 10 branches (0% conflict)", || run_land_batch(0)),
            Case::new("sequential git merge 10 branches (0% conflict)", || {
                run_sequential_merge(0)
            }),
            Case::new("land_batch 10 branches (20% conflict)", || {
                run_land_batch(2)
            }),
            Case::new("sequential git merge 10 branches (20% conflict)", || {
                run_sequential_merge(2)
            }),
            Case::new(
                "restack 5-branch stack (git replay ODB)",
                run_restack_replay,
            ),
            Case::new("restack 5-branch stack (git rebase)", run_restack_rebase),
        ],
        rounds,
        warmup,
    );

    report.extend(rows);
    report.finish();
}
