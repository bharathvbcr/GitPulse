mod common;

use std::path::Path;
use std::process::Command;
use std::time::Instant;
use waylode_lib::engine::{
    GitWriter, RebaseActionKind, RebaseStep, ResetMode, SnapshotKind, SnapshotMode, SnapshotOrigin,
};

fn run_git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .expect("git command should execute");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_test_repo() -> tempfile::TempDir {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().expect("create tempdir");
    run_git(dir.path(), &["init", "-b", "main"]);
    run_git(dir.path(), &["config", "user.name", "Test Developer"]);
    run_git(dir.path(), &["config", "user.email", "dev@example.org"]);
    run_git(dir.path(), &["config", "commit.gpgsign", "false"]);
    std::fs::write(dir.path().join("README.md"), "initial\n").unwrap();
    run_git(dir.path(), &["add", "README.md"]);
    run_git(dir.path(), &["commit", "-m", "chore: initial commit"]);
    common::trust_repo(dir.path());
    dir
}

#[test]
fn ui_mutations_record_v2_snapshots_and_support_multi_step_undo_redo_round_trip() {
    let dir = init_test_repo();
    let repo = dir.path();
    let repo_str = repo.to_str().unwrap();
    let s0_head = run_git(repo, &["rev-parse", "HEAD"]);

    // Op 1: create branch + commit via GitWriter with SnapshotMode::Record { origin: Ui }
    GitWriter::create_branch_with_snapshot(
        repo_str,
        "feature",
        None,
        SnapshotMode::Record {
            origin: SnapshotOrigin::Ui,
        },
    )
    .expect("create branch");

    std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
    GitWriter::quick_commit_with_policy_snapshot(
        repo_str,
        "feat: add a.txt",
        waylode_lib::engine::git_writer::SecretPolicy::Enforce,
        SnapshotMode::Record {
            origin: SnapshotOrigin::Ui,
        },
    )
    .expect("quick commit");
    let s1_head = run_git(repo, &["rev-parse", "HEAD"]);
    assert_ne!(s0_head, s1_head);

    // Op 2: delete the feature branch
    GitWriter::delete_branch_with_snapshot(
        repo_str,
        "feature",
        false,
        SnapshotMode::Record {
            origin: SnapshotOrigin::Ui,
        },
    )
    .expect("delete branch");

    let snaps = GitWriter::list_op_snapshots(repo_str, 50).expect("list snapshots");
    assert_eq!(
        snaps.entries.len(),
        3,
        "create_branch + quick_commit (single snapshot) + delete_branch = 3 snapshots"
    );
    for snap in &snaps.entries {
        assert_eq!(snap.origin, SnapshotOrigin::Ui.as_str());
        assert_eq!(snap.kind, SnapshotKind::Op.as_str());
        assert_eq!(snap.target_seq, None);
    }

    // Undo #1: restores deleted `feature` branch
    let undo1 = GitWriter::undo_latest_op_snapshot_with_gate(repo_str, false, &mut |_| Ok(()))
        .expect("undo #1");
    assert!(
        undo1.inverse_seq.is_some(),
        "undo must record a linked redo snapshot"
    );
    let branches_after_undo1 = run_git(repo, &["branch", "--list", "feature"]);
    assert!(branches_after_undo1.contains("feature"));

    // Undo #2: restores pre-quick-commit state (HEAD back to s0_head)
    let undo2 = GitWriter::undo_latest_op_snapshot_with_gate(repo_str, false, &mut |_| Ok(()))
        .expect("undo #2");
    assert!(undo2.inverse_seq.is_some());
    assert_eq!(run_git(repo, &["rev-parse", "HEAD"]), s0_head);

    // Redo #1: re-applies quick_commit (HEAD back to s1_head, feature branch still present)
    let redo1 =
        GitWriter::redo_op_snapshot_with_gate(repo_str, false, &mut |_| Ok(())).expect("redo #1");
    assert!(redo1.inverse_seq.is_some());
    assert_eq!(run_git(repo, &["rev-parse", "HEAD"]), s1_head);
    assert!(run_git(repo, &["branch", "--list", "feature"]).contains("feature"));
    assert_eq!(
        std::fs::read_to_string(repo.join("a.txt")).unwrap(),
        "hello\n"
    );

    // Redo #2: re-applies delete_branch (`feature` deleted again)
    GitWriter::redo_op_snapshot_with_gate(repo_str, false, &mut |_| Ok(())).expect("redo #2");
    assert!(run_git(repo, &["branch", "--list", "feature"]).is_empty());
}

#[test]
fn compound_rebase_and_restack_record_exactly_one_snapshot() {
    let dir = init_test_repo();
    let repo = dir.path();
    let repo_str = repo.to_str().unwrap();

    let base = run_git(repo, &["rev-parse", "HEAD"]);
    std::fs::write(repo.join("f1.txt"), "one\n").unwrap();
    run_git(repo, &["add", "f1.txt"]);
    run_git(repo, &["commit", "-m", "first"]);
    let c1 = run_git(repo, &["rev-parse", "HEAD"]);

    std::fs::write(repo.join("f2.txt"), "two\n").unwrap();
    run_git(repo, &["add", "f2.txt"]);
    run_git(repo, &["commit", "-m", "second"]);
    let c2 = run_git(repo, &["rev-parse", "HEAD"]);

    let steps = vec![
        RebaseStep {
            commit_id: c1.clone(),
            action: RebaseActionKind::Pick,
        },
        RebaseStep {
            commit_id: c2.clone(),
            action: RebaseActionKind::Reword("second reworded".to_string()),
        },
    ];

    GitWriter::execute_rebase_sequence_with_snapshot(
        repo_str,
        &base,
        &steps,
        SnapshotMode::Record {
            origin: SnapshotOrigin::Ui,
        },
    )
    .expect("execute rebase sequence");

    let snaps = GitWriter::list_op_snapshots(repo_str, 50).expect("list snapshots");
    assert_eq!(
        snaps.entries.len(),
        1,
        "compound interactive rebase must record exactly one snapshot"
    );
    assert_eq!(snaps.entries[0].origin, "ui");
    assert_eq!(snaps.entries[0].kind, "op");
    let rebased_head = run_git(repo, &["rev-parse", "HEAD"]);
    assert_ne!(rebased_head, c2);

    // Undo restores exact pre-rebase HEAD
    GitWriter::undo_latest_op_snapshot_with_gate(repo_str, false, &mut |_| Ok(()))
        .expect("undo rebase");
    assert_eq!(run_git(repo, &["rev-parse", "HEAD"]), c2);

    // Redo restores exact post-rebase HEAD
    GitWriter::redo_op_snapshot_with_gate(repo_str, false, &mut |_| Ok(())).expect("redo rebase");
    assert_eq!(run_git(repo, &["rev-parse", "HEAD"]), rebased_head);
}

#[test]
#[ignore = "benchmark: run with --ignored --nocapture"]
fn benchmark_snapshot_overhead_commit_rebase_reset_undo_redo() {
    const RUNS: usize = 12;

    fn stats(mut samples_ms: Vec<f64>) -> (f64, f64, f64, f64) {
        samples_ms.sort_by(|a, b| a.total_cmp(b));
        let median = samples_ms[samples_ms.len() / 2];
        let p95_idx = ((samples_ms.len() as f64) * 0.95).ceil() as usize;
        let p95 = samples_ms[p95_idx.min(samples_ms.len()) - 1];
        let min = *samples_ms.first().unwrap();
        let max = *samples_ms.last().unwrap();
        (median, p95, min, max)
    }

    // 1. Commit (Skip vs Record)
    let mut commit_skip = Vec::with_capacity(RUNS);
    let mut commit_rec = Vec::with_capacity(RUNS);
    let mut undo_times = Vec::with_capacity(RUNS);
    let mut redo_times = Vec::with_capacity(RUNS);
    let mut reset_skip = Vec::with_capacity(RUNS);
    let mut reset_rec = Vec::with_capacity(RUNS);
    let mut rebase_skip = Vec::with_capacity(RUNS);
    let mut rebase_rec = Vec::with_capacity(RUNS);

    for i in 0..RUNS {
        // Commit Skip
        {
            let dir = init_test_repo();
            let repo = dir.path();
            let repo_str = repo.to_str().unwrap();
            std::fs::write(repo.join("bench.txt"), format!("skip {i}\n")).unwrap();
            run_git(repo, &["add", "bench.txt"]);
            let t0 = Instant::now();
            GitWriter::commit_with_policy_snapshot(
                repo_str,
                "bench commit",
                false,
                waylode_lib::engine::git_writer::SecretPolicy::Enforce,
                SnapshotMode::Skip,
            )
            .unwrap();
            commit_skip.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        // Commit Record + Undo + Redo
        {
            let dir = init_test_repo();
            let repo = dir.path();
            let repo_str = repo.to_str().unwrap();
            std::fs::write(repo.join("bench.txt"), format!("rec {i}\n")).unwrap();
            run_git(repo, &["add", "bench.txt"]);
            let t0 = Instant::now();
            GitWriter::commit_with_policy_snapshot(
                repo_str,
                "bench commit",
                false,
                waylode_lib::engine::git_writer::SecretPolicy::Enforce,
                SnapshotMode::Record {
                    origin: SnapshotOrigin::Ui,
                },
            )
            .unwrap();
            commit_rec.push(t0.elapsed().as_secs_f64() * 1000.0);

            let t1 = Instant::now();
            GitWriter::undo_latest_op_snapshot_with_gate(repo_str, false, &mut |_| Ok(())).unwrap();
            undo_times.push(t1.elapsed().as_secs_f64() * 1000.0);

            // Undoing a commit restores its pre-op staged changes via stash_oid,
            // so redoing it requires confirm_dirty = true to overwrite the worktree.
            let t2 = Instant::now();
            GitWriter::redo_op_snapshot_with_gate(repo_str, true, &mut |_| Ok(())).unwrap();
            redo_times.push(t2.elapsed().as_secs_f64() * 1000.0);
        }
        // Reset Skip vs Record
        {
            let dir = init_test_repo();
            let repo = dir.path();
            let repo_str = repo.to_str().unwrap();
            let base = run_git(repo, &["rev-parse", "HEAD"]);
            std::fs::write(repo.join("r.txt"), format!("r {i}\n")).unwrap();
            run_git(repo, &["add", "r.txt"]);
            run_git(repo, &["commit", "-m", "second"]);
            let t0 = Instant::now();
            GitWriter::reset_with_snapshot(repo_str, ResetMode::Hard, &base, SnapshotMode::Skip)
                .unwrap();
            reset_skip.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        {
            let dir = init_test_repo();
            let repo = dir.path();
            let repo_str = repo.to_str().unwrap();
            let base = run_git(repo, &["rev-parse", "HEAD"]);
            std::fs::write(repo.join("r.txt"), format!("r {i}\n")).unwrap();
            run_git(repo, &["add", "r.txt"]);
            run_git(repo, &["commit", "-m", "second"]);
            let t0 = Instant::now();
            GitWriter::reset_with_snapshot(
                repo_str,
                ResetMode::Hard,
                &base,
                SnapshotMode::Record {
                    origin: SnapshotOrigin::Ui,
                },
            )
            .unwrap();
            reset_rec.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        // Rebase Skip vs Record
        for (mode, bucket) in [
            (SnapshotMode::Skip, &mut rebase_skip),
            (
                SnapshotMode::Record {
                    origin: SnapshotOrigin::Ui,
                },
                &mut rebase_rec,
            ),
        ] {
            let dir = init_test_repo();
            let repo = dir.path();
            let repo_str = repo.to_str().unwrap();
            let base = run_git(repo, &["rev-parse", "HEAD"]);
            std::fs::write(repo.join("rb.txt"), format!("rb {i}\n")).unwrap();
            run_git(repo, &["add", "rb.txt"]);
            run_git(repo, &["commit", "-m", "rb"]);
            let c1 = run_git(repo, &["rev-parse", "HEAD"]);
            let steps = vec![RebaseStep {
                commit_id: c1,
                action: RebaseActionKind::Reword("rb reworded".to_string()),
            }];
            let t0 = Instant::now();
            GitWriter::execute_rebase_sequence_with_snapshot(repo_str, &base, &steps, mode)
                .unwrap();
            bucket.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
    }

    for (name, skip, rec) in [
        ("commit", commit_skip, commit_rec),
        ("reset", reset_skip, reset_rec),
        ("rebase", rebase_skip, rebase_rec),
    ] {
        let (sm, sp95, smin, smax) = stats(skip);
        let (rm, rp95, rmin, rmax) = stats(rec);
        println!(
            "{name}: baseline median={sm:.1}ms p95={sp95:.1}ms [{smin:.1}..{smax:.1}] | post median={rm:.1}ms p95={rp95:.1}ms [{rmin:.1}..{rmax:.1}] | overhead={:.1}ms",
            rm - sm
        );
        assert!(
            rm - sm < 150.0,
            "{name} median snapshot overhead {:.1}ms exceeded 150ms budget",
            rm - sm
        );
    }
    let (um, up95, umin, umax) = stats(undo_times);
    let (rdm, rdp95, rdmin, rdmax) = stats(redo_times);
    println!("undo: median={um:.1}ms p95={up95:.1}ms [{umin:.1}..{umax:.1}]");
    println!("redo: median={rdm:.1}ms p95={rdp95:.1}ms [{rdmin:.1}..{rdmax:.1}]");
}
