// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Study 008 reproducible benchmark harness for the deterministic stuck-agent
//! and scope-drift watchdog.
//!
//! Double-gated: requires `--features research-drift-watchdog` at compile time
//! and `WAYLODE_RESEARCH_DRIFT_WATCHDOG=1` at runtime.
//!
//! Run:
//! ```bash
//! WAYLODE_RESEARCH_DRIFT_WATCHDOG=1 cargo run --no-default-features \
//!   --features research-drift-watchdog --example waylode-drift-watchdog
//! ```

use std::hint::black_box;
use std::time::Instant;
use waylode_lib::engine::research_drift_watchdog::{
    evaluate_lanes_sweep, require_runtime_flag, FileHashSample, LaneWatchdogInput, WatchdogConfig,
};

const BRANCH_COUNTS: [usize; 3] = [10, 50, 100];
const ROUNDS: usize = 9;
const NOISE_SAMPLES: usize = 9;

fn build_workload(branches: usize, now_ms: u64, inject_faults: bool) -> Vec<LaneWatchdogInput> {
    let mut inputs = Vec::with_capacity(branches);
    for i in 0..branches {
        let dir = format!("src/pkg_{i:03}/");
        let file = format!("src/pkg_{i:03}/mod.rs");
        let mut last_hb = now_ms - ((i as u64 % 40) * 1_000);
        let mut retries = (i % 3) as u32;
        let mut touched = vec![file.clone()];
        let mut history = vec![
            FileHashSample {
                path: file.clone(),
                sha256: format!("h1-{i}"),
                observed_at_ms: now_ms - 45_000,
            },
            FileHashSample {
                path: file.clone(),
                sha256: format!("h2-{i}"),
                observed_at_ms: now_ms - 30_000,
            },
            FileHashSample {
                path: file.clone(),
                sha256: format!("h3-{i}"),
                observed_at_ms: now_ms - 15_000,
            },
        ];

        if inject_faults {
            match i % 10 {
                0 => {
                    // Injected stale heartbeat at 60s.
                    last_hb = now_ms - 60_000;
                }
                1 => {
                    // Injected retry loop.
                    retries = 3;
                }
                2 => {
                    // Injected alternating file-hash oscillation (A -> B -> A -> B).
                    history = vec![
                        FileHashSample {
                            path: file.clone(),
                            sha256: format!("osc-a-{i}"),
                            observed_at_ms: now_ms - 40_000,
                        },
                        FileHashSample {
                            path: file.clone(),
                            sha256: format!("osc-b-{i}"),
                            observed_at_ms: now_ms - 30_000,
                        },
                        FileHashSample {
                            path: file.clone(),
                            sha256: format!("osc-a-{i}"),
                            observed_at_ms: now_ms - 20_000,
                        },
                        FileHashSample {
                            path: file.clone(),
                            sha256: format!("osc-b-{i}"),
                            observed_at_ms: now_ms - 10_000,
                        },
                    ];
                }
                3 => {
                    // Injected out-of-cone/out-of-lease scope drift.
                    touched.push(format!("src/other_{i:03}/drift.rs"));
                }
                _ => {}
            }
        } else if i % 10 == 0 {
            // Single intentional revert on normal edits (must not trigger false positive).
            history.push(FileHashSample {
                path: file.clone(),
                sha256: format!("h2-{i}"),
                observed_at_ms: now_ms - 5_000,
            });
        }

        inputs.push(LaneWatchdogInput {
            subject_id: format!("lane-{i:03}"),
            branch: Some(format!("feat/branch-{i:03}")),
            last_heartbeat_ms: last_hb,
            consecutive_retries: retries,
            file_hash_history: history,
            touched_files: touched,
            sparse_cone: vec![dir.clone()],
            lease_scopes: vec![dir],
        });
    }
    inputs
}

/// Baseline unguarded scan: checks only 4-hour `LANE_CLAIM_TTL_MS` expiration.
fn baseline_ttl_only_sweep(inputs: &[LaneWatchdogInput], now_ms: u64) -> usize {
    const FOUR_HOURS_MS: u64 = 4 * 60 * 60 * 1000;
    inputs
        .iter()
        .filter(|lane| now_ms.saturating_sub(lane.last_heartbeat_ms) >= FOUR_HOURS_MS)
        .count()
}

fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn stats(samples: &[f64]) -> (f64, f64, f64, f64) {
    let mut s = samples.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let min = s[0];
    let median = percentile_sorted(&s, 0.5);
    let q1 = percentile_sorted(&s, 0.25);
    let q3 = percentile_sorted(&s, 0.75);
    let iqr = q3 - q1;
    let max = *s.last().unwrap();
    (min, median, iqr, max)
}

fn main() {
    if let Err(err) = require_runtime_flag() {
        eprintln!("{err}");
        std::process::exit(2);
    }

    let now_ms = 1_000_000u64;
    let config = WatchdogConfig::default();

    // 1. Timing noise floor (empty Instant::now() measurement overhead).
    let mut noise_ms = Vec::with_capacity(NOISE_SAMPLES);
    for _ in 0..NOISE_SAMPLES {
        let t0 = Instant::now();
        black_box(0usize);
        noise_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    let (n_min, n_med, n_iqr, n_max) = stats(&noise_ms);

    // 2. Prebuild workloads for 10, 50, and 100 concurrent branches.
    let workloads: Vec<(usize, Vec<LaneWatchdogInput>)> = BRANCH_COUNTS
        .iter()
        .map(|&n| (n, build_workload(n, now_ms, true)))
        .collect();

    // Interleaved min-of-N benchmark: alternate baseline and watchdog across all branch counts per round.
    let mut baseline_times: [Vec<f64>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut watchdog_times: [Vec<f64>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut detected_counts: [usize; 3] = [0; 3];
    let mut baseline_detected: [usize; 3] = [0; 3];

    for _round in 0..ROUNDS {
        for (idx, (_n, inputs)) in workloads.iter().enumerate() {
            let t0 = Instant::now();
            let b_hits = black_box(baseline_ttl_only_sweep(black_box(inputs), now_ms));
            baseline_times[idx].push(t0.elapsed().as_secs_f64() * 1000.0);
            baseline_detected[idx] = b_hits;

            let t1 = Instant::now();
            let report =
                evaluate_lanes_sweep(black_box(inputs), now_ms, &config).expect("watchdog sweep");
            watchdog_times[idx].push(t1.elapsed().as_secs_f64() * 1000.0);
            detected_counts[idx] = report.flagged_lanes;
        }
    }

    // 3. False-positive audit on 100 normal multi-step edit branches.
    let clean_100 = build_workload(100, now_ms, false);
    let clean_report = evaluate_lanes_sweep(&clean_100, now_ms, &config).expect("clean sweep");
    let fp_rate_pct =
        (clean_report.flagged_lanes as f64 / clean_report.lanes_checked as f64) * 100.0;

    println!("# Study 008 Deterministic Watchdog Benchmark Output");
    println!();
    println!("## Timing Noise Floor (n = {NOISE_SAMPLES})");
    println!("- Median: `{n_med:.6} ms`");
    println!("- IQR: `{n_iqr:.6} ms`");
    println!("- Min / Max: `{n_min:.6} ms` / `{n_max:.6} ms`");
    println!();
    println!("## Interleaved Min-of-N Sweep Benchmarks (N = {ROUNDS} rounds)");
    println!();
    println!("| Concurrent Branches | Baseline TTL-Only Min (ms) | Baseline Median (ms) | Baseline Detected | Watchdog Min (ms) | Watchdog Median (ms) | Watchdog IQR (ms) | Watchdog Flagged | Budget (`< 50 ms`) |");
    println!("| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |");
    for (idx, &n) in BRANCH_COUNTS.iter().enumerate() {
        let (b_min, b_med, _, _) = stats(&baseline_times[idx]);
        let (w_min, w_med, w_iqr, _) = stats(&watchdog_times[idx]);
        let pass = if w_min < 50.0 && w_med < 50.0 {
            "PASS"
        } else {
            "FAIL"
        };
        println!(
            "| {n} | {b_min:.4} | {b_med:.4} | {} | **{w_min:.4}** | {w_med:.4} | {w_iqr:.4} | {}/{n} | {pass} |",
            baseline_detected[idx], detected_counts[idx]
        );
    }
    println!();
    println!("## False-Positive Audit (100 Normal Multi-Step Edit Branches)");
    println!(
        "- Flagged: `{}/{}` (`{fp_rate_pct:.2}%`, refutation threshold `> 5.0%`)",
        clean_report.flagged_lanes, clean_report.lanes_checked
    );
}
