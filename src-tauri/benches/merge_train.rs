//! Batched ODB merge train (`LandQueueRegistry`) and `git replay` stack
//! restacking benchmarks on the shared `benches/common` harness.
//!
//! Run with:
//!   cargo bench --manifest-path src-tauri/Cargo.toml --locked --bench merge_train -- --smoke
//!
//! Rows:
//! * `aimd_10br_clean`: 10 non-conflicting branches landed via AIMD
//!   `LandQueueRegistry::submit_batch` (keeps the working tree untouched).
//! * `aimd_10br_20pct_conflict`: 10 branches where 2 conflict on a shared file
//!   and 8 are clean, verifying conflict isolation (8 landed, 2 conflicts).
//! * `fixed_1_10br_clean`: 10 clean branches with fixed batch size 1.
//! * `fixed_4_10br_clean`: 10 clean branches with fixed batch size 4.
//! * `bare_git_merge_10br_clean`: sequential working-tree `git merge` control.
//! * `git_replay_restack_10br_dirty`: 10-branch stack restacked onto a moved
//!   `main` with a disjoint dirty file in the working tree via
//!   `GitWriter::restack` (`git replay`).
//! * `git_rebase_10br_dirty`: sequential `git rebase` control with stash/pop
//!   for the disjoint dirty file.

mod common;

use common::fixture::{build_repo, git, Repo, Spec};
use common::{interleave, Case, Report, Sample};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use waylode_lib::engine::git_writer::GitWriter;
use waylode_lib::engine::land_queue::{LandError, LandQueueConfig, LandQueueRegistry, LandRequest};

const SPEC: Spec = Spec {
    files: 24,
    dirs: 4,
    extra_commits: 1,
    touch: 2,
    linked_worktrees: 0,
};

const BRANCHES: usize = 10;

fn rev_parse(repo: &Path, rev: &str) -> String {
    git(repo, &["rev-parse", rev]).trim().to_string()
}

/// Builds a fresh 24-file repository with `BRANCHES` branches forked from `main`.
/// When `conflicts > 0`, the last `conflicts` branches make conflicting edits to
/// `shared_conflict.txt` (which `main` also modifies after the fork point).
fn build_land_fixture(root: &Path, conflicts: usize) -> (Repo, Vec<(String, String)>) {
    let repo = build_repo(root, &SPEC);
    std::fs::write(repo.main.join("shared_conflict.txt"), "base-line\n")
        .expect("write shared_conflict.txt");
    git(&repo.main, &["add", "shared_conflict.txt"]);
    git(
        &repo.main,
        &["commit", "-q", "-m", "chore: add shared file"],
    );
    let base_oid = rev_parse(&repo.main, "HEAD");

    let mut branches = Vec::with_capacity(BRANCHES);
    let clean_count = BRANCHES.saturating_sub(conflicts);

    for idx in 0..BRANCHES {
        let name = format!("agent/lane-{idx:02}");
        git(&repo.main, &["checkout", "-q", "-b", &name, &base_oid]);
        if idx < clean_count {
            let file = format!("lane_{idx:02}.txt");
            std::fs::write(repo.main.join(&file), format!("lane {idx} work\n"))
                .expect("write lane file");
            git(&repo.main, &["add", &file]);
            git(
                &repo.main,
                &["commit", "-q", "-m", &format!("feat: lane {idx}")],
            );
        } else {
            std::fs::write(
                repo.main.join("shared_conflict.txt"),
                format!("conflicting edit from lane {idx}\n"),
            )
            .expect("write conflicting edit");
            git(&repo.main, &["add", "shared_conflict.txt"]);
            git(
                &repo.main,
                &["commit", "-q", "-m", &format!("feat: conflict lane {idx}")],
            );
        }
        let oid = rev_parse(&repo.main, "HEAD");
        branches.push((name, oid));
    }

    git(&repo.main, &["checkout", "-q", "main"]);
    if conflicts > 0 {
        std::fs::write(
            repo.main.join("shared_conflict.txt"),
            "mainline authoritative edit\n",
        )
        .expect("write mainline conflict");
        git(&repo.main, &["add", "shared_conflict.txt"]);
        git(
            &repo.main,
            &["commit", "-q", "-m", "chore: advance main on shared file"],
        );
    }

    (repo, branches)
}

fn run_land_queue_case(config: LandQueueConfig, conflicts: usize) -> Sample {
    let temp = tempfile::tempdir().expect("tempdir");
    let (repo, branches) = build_land_fixture(temp.path(), conflicts);
    let registry = Arc::new(LandQueueRegistry::new(config));

    let requests: Vec<LandRequest> = branches
        .iter()
        .map(|(branch, oid)| {
            LandRequest::new(repo.main.clone(), branch.clone(), "main", oid.clone())
        })
        .collect();

    let started = Instant::now();
    let outcomes = registry.submit_batch(requests);
    let elapsed = started.elapsed();
    registry.close();

    let mut landed = 0u64;
    let mut conflict_count = 0u64;
    let mut quarantine_runs = 0usize;
    for outcome in outcomes {
        match outcome {
            Ok(ok) => {
                landed += 1;
                quarantine_runs = quarantine_runs.max(ok.telemetry.quarantine_runs);
            }
            Err(LandError::Conflict { .. }) => {
                conflict_count += 1;
            }
            Err(other) => {
                panic!("unexpected LandError in merge_train bench: {other:?}");
            }
        }
    }

    let expected_landed = (BRANCHES - conflicts) as u64;
    let expected_conflicts = conflicts as u64;
    assert_eq!(landed, expected_landed, "expected {expected_landed} landed");
    assert_eq!(
        conflict_count, expected_conflicts,
        "expected {expected_conflicts} conflicts"
    );

    Sample::default()
        .elapsed(elapsed)
        .counter("branches", BRANCHES as u64)
        .counter("landed", landed)
        .counter("conflicts", conflict_count)
        .metric("quarantine_runs", quarantine_runs as f64)
}

fn run_bare_git_merge_case() -> Sample {
    let temp = tempfile::tempdir().expect("tempdir");
    let (repo, branches) = build_land_fixture(temp.path(), 0);

    let started = Instant::now();
    for (branch, _) in &branches {
        git(&repo.main, &["merge", "--no-edit", "-q", branch]);
    }
    let elapsed = started.elapsed();

    Sample::default()
        .elapsed(elapsed)
        .counter("branches", BRANCHES as u64)
        .counter("landed", BRANCHES as u64)
        .counter("conflicts", 0)
}

/// Builds a 10-branch linear stack (`stack-00` -> ... -> `stack-09`) forked
/// from `main`, advances `main` by 1 disjoint commit, and leaves a disjoint
/// dirty file in `main`'s working tree.
fn build_stack_fixture(root: &Path) -> (Repo, Vec<String>, String) {
    let repo = build_repo(root, &SPEC);
    let old_base = rev_parse(&repo.main, "HEAD");

    let mut parent = "main".to_string();
    let mut stack = Vec::with_capacity(BRANCHES);
    for idx in 0..BRANCHES {
        let name = format!("stack-{idx:02}");
        git(&repo.main, &["checkout", "-q", "-b", &name, &parent]);
        let file = format!("stack_{idx:02}.txt");
        std::fs::write(repo.main.join(&file), format!("stack layer {idx}\n"))
            .expect("write stack file");
        git(&repo.main, &["add", &file]);
        git(
            &repo.main,
            &["commit", "-q", "-m", &format!("feat: stack {idx}")],
        );
        stack.push(name.clone());
        parent = name;
    }

    git(&repo.main, &["checkout", "-q", "main"]);
    std::fs::write(repo.main.join("main_advance.txt"), "new mainline commit\n")
        .expect("write main_advance.txt");
    git(&repo.main, &["add", "main_advance.txt"]);
    git(&repo.main, &["commit", "-q", "-m", "chore: advance main"]);

    // Disjoint dirty working-tree file (tracked & modified).
    let dirty_path = repo.file(0, &SPEC);
    std::fs::write(&dirty_path, "// disjoint dirty wip\n").expect("dirty file");

    (repo, stack, old_base)
}

fn run_git_replay_restack_case() -> Sample {
    let temp = tempfile::tempdir().expect("tempdir");
    let (repo, stack, _old_base) = build_stack_fixture(temp.path());
    let dirty_path = repo.file(0, &SPEC);

    let started = Instant::now();
    let mut onto = "main".to_string();
    for branch in &stack {
        GitWriter::restack(repo.path(), branch, &onto)
            .unwrap_or_else(|err| panic!("GitWriter::restack({branch} -> {onto}) failed: {err:?}"));
        onto = branch.clone();
    }
    let elapsed = started.elapsed();

    let dirty_after = std::fs::read_to_string(&dirty_path).expect("read dirty file");
    assert_eq!(
        dirty_after, "// disjoint dirty wip\n",
        "dirty file preserved"
    );

    Sample::default()
        .elapsed(elapsed)
        .counter("branches", BRANCHES as u64)
        .counter("restacked", BRANCHES as u64)
}

fn run_git_rebase_restack_case() -> Sample {
    let temp = tempfile::tempdir().expect("tempdir");
    let (repo, stack, old_base) = build_stack_fixture(temp.path());
    let dirty_path = repo.file(0, &SPEC);

    let started = Instant::now();
    git(&repo.main, &["stash", "push", "-q", "-m", "bench-dirty"]);
    let mut prev_old_tip = old_base;
    let mut prev_new_tip = "main".to_string();
    for branch in &stack {
        let current_old_tip = rev_parse(&repo.main, branch);
        git(
            &repo.main,
            &[
                "rebase",
                "-q",
                "--onto",
                &prev_new_tip,
                &prev_old_tip,
                branch,
            ],
        );
        prev_old_tip = current_old_tip;
        prev_new_tip = branch.clone();
    }
    git(&repo.main, &["checkout", "-q", "main"]);
    git(&repo.main, &["stash", "pop", "-q"]);
    let elapsed = started.elapsed();

    let dirty_after = std::fs::read_to_string(&dirty_path).expect("read dirty file");
    assert_eq!(
        dirty_after, "// disjoint dirty wip\n",
        "dirty file preserved"
    );

    Sample::default()
        .elapsed(elapsed)
        .counter("branches", BRANCHES as u64)
        .counter("restacked", BRANCHES as u64)
}

fn main() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let mut report = Report::new("merge_train");
    report.note(
        "fixture: 24-file repo, 10 branches per sample, hermetic HOME, production spawn rate lifted",
    );

    let rounds = report.opts.samples(5);
    let warmup = report.opts.warmup(1);

    let cases = vec![
        Case::new("aimd_10br_clean", || {
            run_land_queue_case(
                LandQueueConfig {
                    window: Duration::from_millis(2),
                    ..LandQueueConfig::default()
                },
                0,
            )
        }),
        Case::new("aimd_10br_20pct_conflict", || {
            run_land_queue_case(
                LandQueueConfig {
                    window: Duration::from_millis(2),
                    ..LandQueueConfig::default()
                },
                2,
            )
        }),
        Case::new("fixed_1_10br_clean", || {
            run_land_queue_case(
                LandQueueConfig {
                    window: Duration::from_millis(2),
                    initial_max_size: 1,
                    hard_cap: 1,
                    ..LandQueueConfig::default()
                },
                0,
            )
        }),
        Case::new("fixed_4_10br_clean", || {
            run_land_queue_case(
                LandQueueConfig {
                    window: Duration::from_millis(2),
                    initial_max_size: 4,
                    hard_cap: 4,
                    ..LandQueueConfig::default()
                },
                0,
            )
        }),
        Case::new("bare_git_merge_10br_clean", run_bare_git_merge_case),
        Case::new("git_replay_restack_10br_dirty", run_git_replay_restack_case),
        Case::new("git_rebase_10br_dirty", run_git_rebase_restack_case),
    ];

    let rows = interleave(cases, rounds, warmup);
    report.extend(rows);
    report.finish();
}
