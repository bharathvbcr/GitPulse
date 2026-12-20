// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! 50-worktree committed-divergence benchmark (`committed_divergence_for_path`
//! and `committed_divergence_for_repo`).
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench divergence_50_worktrees`
//!
//! Builds a deterministic 50-worktree repository (1 main + 49 diverged linked
//! worktrees), establishes the host noise floor with an interleaved null A/A
//! pair, profiles exact top-level Git subprocess counts via `GIT_TRACE2_EVENT`,
//! and measures interleaved min-of-N latencies and spread.

mod common;

use common::fixture::{argv_shape, git, git_process_profile, trust_repo};
use common::{interleave, Case, Report, Sample};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use waylode_lib::insights::merge_conflicts::{
    committed_divergence_for_path, committed_divergence_for_repo,
};

const LINKED_WORKTREES: usize = 49;
const BUDGET: Duration = Duration::from_secs(10);

fn build_50_worktree_fixture(root: &std::path::Path) -> PathBuf {
    let main = root.join("main");
    std::fs::create_dir_all(&main).expect("create main dir");
    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["config", "user.name", "Bench"]);
    git(&main, &["config", "user.email", "bench@example.com"]);
    git(&main, &["config", "commit.gpgsign", "false"]);

    std::fs::write(
        main.join("shared.txt"),
        "line1\nline2\nline3\nline4\nline5\n",
    )
    .expect("write shared.txt");
    std::fs::write(main.join("seed.txt"), "seed\n").expect("write seed.txt");
    git(&main, &["add", "-A"]);
    git(&main, &["commit", "-q", "-m", "chore: seed"]);
    let base_oid = git(&main, &["rev-parse", "HEAD"]).trim().to_string();

    // Advance main on shared.txt so sibling edits create both conflict and clean-overlap cases.
    std::fs::write(
        main.join("shared.txt"),
        "MAIN1\nline2\nline3\nline4\nline5\n",
    )
    .expect("write main shared.txt");
    git(&main, &["add", "shared.txt"]);
    git(&main, &["commit", "-q", "-m", "feat: main edit"]);

    for i in 0..LINKED_WORKTREES {
        let wt = root.join(format!("wt-{i:02}"));
        let branch = format!("lane-{i:02}");
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &branch,
                wt.to_str().expect("utf8 path"),
                &base_oid,
            ],
        );
        if i == 0 {
            // Direct merge conflict on shared.txt line1.
            std::fs::write(
                wt.join("shared.txt"),
                "CONFLICT1\nline2\nline3\nline4\nline5\n",
            )
            .expect("write conflict");
        } else if i == 1 {
            // Non-conflicting committed overlap on shared.txt line5.
            std::fs::write(wt.join("shared.txt"), "line1\nline2\nline3\nline4\nSIB5\n")
                .expect("write overlap");
        } else {
            std::fs::write(wt.join(format!("lane_{i:02}.txt")), format!("lane {i}\n"))
                .expect("write disjoint");
        }
        git(&wt, &["add", "-A"]);
        git(&wt, &["commit", "-q", "-m", &format!("feat: lane {i:02}")]);
    }

    trust_repo(&main);
    main
}

fn summarize_spawns(procs: &[common::fixture::GitProc]) -> (u64, BTreeMap<String, u64>) {
    let mut by_shape: BTreeMap<String, u64> = BTreeMap::new();
    let mut total = 0u64;
    for proc in procs.iter().filter(|p| p.top_level) {
        *by_shape.entry(argv_shape(&proc.argv)).or_default() += 1;
        total += 1;
    }
    (total, by_shape)
}

fn main() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let mut report = Report::new("divergence_50_worktrees");
    let temp = tempfile::tempdir().expect("tempdir");

    let preflight = waylode_lib::engine::git_cli::git_preflight();
    assert_eq!(
        preflight.status,
        waylode_lib::engine::git_cli::GitPreflightStatus::Ok,
        "git did not pass preflight ({:?})",
        preflight.message
    );

    let main = build_50_worktree_fixture(temp.path());
    let main_str = main.to_str().expect("utf8 path").to_string();

    // 1. Interleaved null A/A pair to establish the host noise floor.
    let null_a_str = main_str.clone();
    let null_a_path = main.clone();
    let null_b_str = main_str.clone();
    let null_b_path = main.clone();
    let null_rows = interleave(
        vec![
            Case::new("noise_floor null A (clean path)", move || {
                let scan = committed_divergence_for_path(
                    &null_a_str,
                    &null_a_path,
                    "untouched.txt",
                    BUDGET,
                );
                std::hint::black_box(&scan);
                Sample::default().counter("diverged", scan.diverged.len() as u64)
            }),
            Case::new("noise_floor null B (clean path)", move || {
                let scan = committed_divergence_for_path(
                    &null_b_str,
                    &null_b_path,
                    "untouched.txt",
                    BUDGET,
                );
                std::hint::black_box(&scan);
                Sample::default().counter("diverged", scan.diverged.len() as u64)
            }),
        ],
        report.opts.samples(5),
        report.opts.warmup(1),
    );
    let noise_floor_ns = null_rows[0]
        .min()
        .as_nanos()
        .abs_diff(null_rows[1].min().as_nanos()) as f64;
    report.extend(null_rows);

    // 2. Exact Git subprocess counts via trace2.
    let (_, clean_path_procs) = git_process_profile(
        || {
            let _ = committed_divergence_for_path(&main_str, &main, "untouched.txt", BUDGET);
        },
        || {
            let scan = committed_divergence_for_path(&main_str, &main, "untouched.txt", BUDGET);
            assert!(scan.diverged.is_empty());
        },
    );
    let (clean_path_spawns, clean_path_shapes) = summarize_spawns(&clean_path_procs);

    let (_, touched_path_procs) = git_process_profile(
        || {
            let _ = committed_divergence_for_path(&main_str, &main, "shared.txt", BUDGET);
        },
        || {
            let scan = committed_divergence_for_path(&main_str, &main, "shared.txt", BUDGET);
            assert_eq!(scan.diverged.len(), 2);
        },
    );
    let (touched_path_spawns, touched_path_shapes) = summarize_spawns(&touched_path_procs);

    let (_, repo_procs) = git_process_profile(
        || {
            let _ = committed_divergence_for_repo(&main_str, &main, None, BUDGET);
        },
        || {
            let scan = committed_divergence_for_repo(&main_str, &main, None, BUDGET);
            assert!(scan.ok, "repo scan failed: {}", scan.incomplete_reason);
            assert_eq!(scan.diverged.len(), 2);
        },
    );
    let (repo_spawns, repo_shapes) = summarize_spawns(&repo_procs);

    report.note(format!(
        "50-worktree fixture ({} linked + main); noise_floor_ns={noise_floor_ns:.0}",
        LINKED_WORKTREES
    ));
    report.note(format!(
        "spawns: path(clean)={clean_path_spawns} {clean_path_shapes:?}; path(touched)={touched_path_spawns} {touched_path_shapes:?}; repo={repo_spawns} {repo_shapes:?}"
    ));

    // 3. Interleaved min-of-N timings across all three divergence workloads.
    let p_clean_str = main_str.clone();
    let p_clean_path = main.clone();
    let p_touch_str = main_str.clone();
    let p_touch_path = main.clone();
    let r_str = main_str.clone();
    let r_path = main.clone();

    let rows = interleave(
        vec![
            Case::new("committed_divergence_for_path (50 wt, clean)", move || {
                let scan = committed_divergence_for_path(
                    &p_clean_str,
                    &p_clean_path,
                    "untouched.txt",
                    BUDGET,
                );
                std::hint::black_box(&scan);
                Sample::default()
                    .counter("diverged", scan.diverged.len() as u64)
                    .counter("git_spawns", clean_path_spawns)
                    .metric("noise_floor_ns", noise_floor_ns)
            }),
            Case::new(
                "committed_divergence_for_path (50 wt, touched)",
                move || {
                    let scan = committed_divergence_for_path(
                        &p_touch_str,
                        &p_touch_path,
                        "shared.txt",
                        BUDGET,
                    );
                    std::hint::black_box(&scan);
                    Sample::default()
                        .counter("diverged", scan.diverged.len() as u64)
                        .counter("git_spawns", touched_path_spawns)
                        .metric("noise_floor_ns", noise_floor_ns)
                },
            ),
            Case::new("committed_divergence_for_repo (50 wt)", move || {
                let scan = committed_divergence_for_repo(&r_str, &r_path, None, BUDGET);
                std::hint::black_box(&scan);
                Sample::default()
                    .counter("diverged", scan.diverged.len() as u64)
                    .counter("git_spawns", repo_spawns)
                    .metric("noise_floor_ns", noise_floor_ns)
            }),
        ],
        report.opts.samples(5),
        report.opts.warmup(1),
    );
    report.extend(rows);
    report.finish();
}
