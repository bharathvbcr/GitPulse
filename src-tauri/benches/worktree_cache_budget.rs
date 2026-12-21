// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Interleaved min-of-N benchmark comparing pre-fix uncapped worktree cache
//! cloning (`CacheSelection::default()`) against post-fix LRU-budgeted cloning
//! (`CacheSelection::for_new_worktree()`) across 10, 50, and 100 concurrent
//! branches.
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench worktree_cache_budget -- --smoke`

mod common;

use common::fixture::{build_repo, git, trust_repo, Spec};
use common::{interleave, Case, Report, Sample};
use std::path::{Path, PathBuf};
use waylode_lib::engine::cow_clone::{clone_ignored_caches, CacheSelection};

const SPEC: Spec = Spec {
    files: 8,
    dirs: 2,
    extra_commits: 0,
    touch: 1,
    linked_worktrees: 0,
};

/// Simulated per-branch private `target/` payload (64 KiB per branch; scales
/// proportionally to the 50 GiB production default `DEFAULT_MAX_WORKTREE_PRIVATE_BYTES`
/// so 100 concurrent branches exercise real LRU eviction without writing 100+ GiB).
const BRANCH_TARGET_BYTES: usize = 64 * 1024;
/// Budget cap: 512 KiB (8 branch targets), enforcing bounded disk usage across
/// 10, 50, and 100 concurrent branches.
const TEST_PRIVATE_BYTE_CAP: u64 = 512 * 1024;

fn dir_bytes(path: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in rd.flatten() {
        let p = entry.path();
        if let Ok(meta) = std::fs::symlink_metadata(&p) {
            if meta.is_dir() {
                total = total.saturating_add(dir_bytes(&p));
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn setup_fleet(root: &Path, branches: usize) -> (PathBuf, Vec<PathBuf>) {
    let repo = build_repo(root, &SPEC);
    let anchor = repo.main.canonicalize().expect("canonical anchor");
    let exclude = anchor.join(".git/info/exclude");
    let mut ignore = std::fs::read_to_string(&exclude).unwrap_or_default();
    ignore.push_str("target/\n");
    std::fs::write(&exclude, ignore).expect("write exclude");
    std::fs::create_dir_all(anchor.join("target/debug/deps")).expect("mkdir anchor target");
    std::fs::write(anchor.join("target/debug/deps/liba.rlib"), "anchor").expect("write anchor");
    trust_repo(&anchor);

    let lanes_dir = root.join("lanes");
    std::fs::create_dir_all(&lanes_dir).expect("mkdir lanes");
    let mut worktrees = Vec::with_capacity(branches);
    for idx in 0..branches {
        let wt = lanes_dir.join(format!("lane-{idx:03}"));
        let branch = format!("bench/lane-{idx:03}");
        git(
            &anchor,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &branch,
                wt.to_str().expect("utf8"),
            ],
        );
        worktrees.push(wt.canonicalize().expect("canonical wt"));
    }
    (anchor, worktrees)
}

fn run_fleet_round(anchor: &Path, worktrees: &[PathBuf], selection: &CacheSelection) -> Sample {
    // Reset any prior target/ dirs before timing.
    for wt in worktrees {
        let _ = std::fs::remove_dir_all(wt.join("target"));
    }
    let payload = vec![b'a'; BRANCH_TARGET_BYTES];
    let mut peak_disk_bytes = 0u64;
    let mut total_evictions = 0u64;
    let mut total_evicted_bytes = 0u64;

    let started = std::time::Instant::now();
    for wt in worktrees {
        if let Ok(report) = clone_ignored_caches(anchor, wt, selection) {
            total_evictions = total_evictions.saturating_add(report.lru_evictions as u64);
            total_evicted_bytes = total_evicted_bytes.saturating_add(report.lru_evicted_bytes);
        }
        // Simulate branch-private compilation output inside `target/debug/blob.bin`.
        let debug_dir = wt.join("target/debug");
        std::fs::create_dir_all(&debug_dir).expect("mkdir target/debug");
        std::fs::write(debug_dir.join("blob.bin"), &payload).expect("write target blob");

        let current_bytes: u64 = worktrees.iter().map(|w| dir_bytes(&w.join("target"))).sum();
        peak_disk_bytes = peak_disk_bytes.max(current_bytes);
    }
    let elapsed = started.elapsed();
    let final_disk_bytes: u64 = worktrees.iter().map(|w| dir_bytes(&w.join("target"))).sum();

    Sample::default()
        .elapsed(elapsed)
        .counter("branches", worktrees.len() as u64)
        .metric("peak_disk_bytes", peak_disk_bytes as f64)
        .metric("final_disk_bytes", final_disk_bytes as f64)
        .metric("lru_evictions", total_evictions as f64)
        .metric("evicted_bytes", total_evicted_bytes as f64)
}

fn main() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let mut report = Report::new("worktree_cache_budget");
    report.note(format!(
        "Interleaved min-of-N benchmark across 10, 50, and 100 concurrent branches; \
         branch target payload = {} KiB, test private-byte cap = {} KiB (scaled from 50 GiB DEFAULT_MAX_WORKTREE_PRIVATE_BYTES).",
        BRANCH_TARGET_BYTES / 1024,
        TEST_PRIVATE_BYTE_CAP / 1024,
    ));

    let temp = tempfile::tempdir().expect("tempdir");
    let (anchor10, wts10) = setup_fleet(&temp.path().join("f10"), 10);
    let (anchor50, wts50) = setup_fleet(&temp.path().join("f50"), 50);
    let (anchor100, wts100) = setup_fleet(&temp.path().join("f100"), 100);

    let baseline_sel = CacheSelection::unbounded_for_tests();
    let mut budgeted_sel = CacheSelection::for_new_worktree();
    budgeted_sel.max_private_bytes = TEST_PRIVATE_BYTE_CAP;
    budgeted_sel.evict_lru = true;

    let samples = report.opts.samples(5);
    let warmup = report.opts.warmup(1);

    let cases = vec![
        Case::new("baseline_uncapped_10_branches", || {
            run_fleet_round(&anchor10, &wts10, &baseline_sel)
        }),
        Case::new("budgeted_lru_10_branches", || {
            run_fleet_round(&anchor10, &wts10, &budgeted_sel)
        }),
        Case::new("baseline_uncapped_50_branches", || {
            run_fleet_round(&anchor50, &wts50, &baseline_sel)
        }),
        Case::new("budgeted_lru_50_branches", || {
            run_fleet_round(&anchor50, &wts50, &budgeted_sel)
        }),
        Case::new("baseline_uncapped_100_branches", || {
            run_fleet_round(&anchor100, &wts100, &baseline_sel)
        }),
        Case::new("budgeted_lru_100_branches", || {
            run_fleet_round(&anchor100, &wts100, &budgeted_sel)
        }),
    ];

    for row in interleave(cases, samples, warmup) {
        let min_ns = row.min().as_nanos() as f64;
        let p95_ns = row.p95().as_nanos() as f64;
        let noise_floor_pct = if min_ns > 0.0 {
            ((p95_ns - min_ns) / min_ns) * 100.0
        } else {
            0.0
        };
        eprintln!(
            "[noise_floor] {}: min={:.2}ms p95={:.2}ms noise_floor={:.1}% peak_disk_kib={:.0} lru_evictions={:.0}",
            row.name,
            min_ns / 1e6,
            p95_ns / 1e6,
            noise_floor_pct,
            row.metrics.get("peak_disk_bytes").copied().unwrap_or(0.0) / 1024.0,
            row.metrics.get("lru_evictions").copied().unwrap_or(0.0),
        );
        report.push(row);
    }

    report.finish();
}
