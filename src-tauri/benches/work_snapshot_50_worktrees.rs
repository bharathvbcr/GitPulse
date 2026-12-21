// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! 50-worktree Work snapshot benchmark comparing single-pass embedded
//! collisions (`build_work_snapshot`) against the legacy double scan
//! (`list_worktrees_scanned(Dirty)` + standalone `collision_risk`).
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench work_snapshot_50_worktrees`

mod common;

use common::fixture::{git, trust_repo};
use common::{interleave, Case, Report, Sample};
use std::path::PathBuf;
use waylode_lib::engine::worktree::{list_worktrees_scanned, status_scan_count, ScanDepth};
use waylode_lib::insights::collision_risk;
use waylode_lib::work_snapshot::{build_work_snapshot, LEDGER_WINDOW};

const LINKED_WORKTREES: usize = 49;

fn build_50_worktree_fixture(root: &std::path::Path) -> PathBuf {
    let main = root.join("main");
    std::fs::create_dir_all(&main).expect("create main dir");
    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["config", "user.name", "Bench"]);
    git(&main, &["config", "user.email", "bench@example.com"]);
    git(&main, &["config", "commit.gpgsign", "false"]);

    std::fs::write(main.join("shared.txt"), "seed\n").expect("write shared.txt");
    git(&main, &["add", "-A"]);
    git(&main, &["commit", "-q", "-m", "chore: seed"]);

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
            ],
        );
        // Create overlapping uncommitted edits on shared.txt across lanes 0 and 1,
        // and distinct dirty files on remaining lanes.
        if i < 2 {
            std::fs::write(wt.join("shared.txt"), format!("dirty-shared-{i}\n"))
                .expect("write shared dirty");
        } else {
            std::fs::write(wt.join(format!("lane_{i:02}.txt")), format!("dirty-{i}\n"))
                .expect("write lane dirty");
        }
    }

    trust_repo(&main);
    main
}

fn main() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let mut report = Report::new("work_snapshot_50_worktrees");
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

    // 1. Measure exact status scan counts for single-pass vs legacy double scan.
    let before_single = status_scan_count();
    let snap = build_work_snapshot(&main_str, LEDGER_WINDOW);
    let single_scans = status_scan_count().saturating_sub(before_single);

    assert!(snap.worktrees.ok, "worktrees facet failed");
    assert_eq!(snap.worktrees.value.as_ref().unwrap().len(), 50);
    assert!(snap.collisions.ok, "collisions facet failed");
    let embedded_risk = snap.collisions.value.as_ref().unwrap();
    assert_eq!(embedded_risk.scanned_worktrees, 50);
    assert!(
        embedded_risk.items.iter().any(|i| i.path == "shared.txt"),
        "expected shared.txt overlap in single-pass snapshot"
    );
    assert!(
        !snap.operations.value.as_ref().unwrap().truncated,
        "50-worktree operations must not truncate"
    );
    assert!(
        !snap.scopes.value.as_ref().unwrap().truncated,
        "50-worktree scopes must not truncate"
    );

    let before_double = status_scan_count();
    let list = list_worktrees_scanned(&main_str, ScanDepth::Dirty).expect("dirty scan");
    let legacy_risk = collision_risk(&main_str);
    let double_scans = status_scan_count().saturating_sub(before_double);
    assert_eq!(list.len(), 50);
    assert_eq!(legacy_risk.scanned_worktrees, 50);

    assert_eq!(
        single_scans, 50,
        "single-pass snapshot should scan 50 worktrees once"
    );
    assert_eq!(
        double_scans, 100,
        "legacy double scan should scan 50 worktrees twice"
    );

    report.note(format!(
        "50-worktree fixture ({LINKED_WORKTREES} linked + main): single_pass_scans={single_scans}, legacy_double_scans={double_scans} ({:.1}x fewer scans)",
        double_scans as f64 / single_scans.max(1) as f64
    ));

    // 2. Interleaved latency comparison: single-pass build_work_snapshot vs legacy double scan.
    let s_repo = main_str.clone();
    let d_repo = main_str.clone();
    let rows = interleave(
        vec![
            Case::new("single_pass build_work_snapshot (50 wt)", move || {
                let before = status_scan_count();
                let s = build_work_snapshot(&s_repo, LEDGER_WINDOW);
                let scans = status_scan_count().saturating_sub(before);
                let overlaps = s
                    .collisions
                    .value
                    .as_ref()
                    .map_or(0, |c| c.overlapping_files as u64);
                std::hint::black_box(&s);
                Sample::default()
                    .counter("status_scans", scans)
                    .counter("overlaps", overlaps)
            }),
            Case::new(
                "legacy double scan (dirty + collision_risk, 50 wt)",
                move || {
                    let before = status_scan_count();
                    let wts = list_worktrees_scanned(&d_repo, ScanDepth::Dirty).expect("dirty");
                    let risk = collision_risk(&d_repo);
                    let scans = status_scan_count().saturating_sub(before);
                    std::hint::black_box((&wts, &risk));
                    Sample::default()
                        .counter("status_scans", scans)
                        .counter("overlaps", risk.overlapping_files as u64)
                },
            ),
        ],
        report.opts.samples(5),
        report.opts.warmup(1),
    );
    report.extend(rows);
    report.finish();
}
