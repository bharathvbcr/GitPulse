// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Study 008 consolidated reproducible benchmark harness:
//! deterministic stuck-agent & scope-drift watchdog (revert-safe `min_revisits = 2`)
//! and bounded, debounced proactive collision push coordinator.
//!
//! Double-gated: requires `--features research-watchdog` at compile time
//! and `WAYLODE_RESEARCH_WATCHDOG=1` at runtime.
//!
//! Run:
//! ```bash
//! WAYLODE_RESEARCH_WATCHDOG=1 cargo run --manifest-path src-tauri/Cargo.toml \
//!   --no-default-features --features research-watchdog --locked \
//!   --example waylode-watchdog
//! ```

use std::hint::black_box;
use std::time::Instant;
use waylode_lib::engine::research_watchdog::{
    evaluate_lanes_sweep, require_runtime_flag, LaneWatchdogInput, LaneWatchdogTelemetry,
    WatchdogConfig, DEFAULT_HASH_WINDOW_SIZE,
};

const BRANCH_COUNTS: [usize; 3] = [10, 50, 100];
const ROUNDS: usize = 9;

fn build_workload(branches: usize, now_ms: u64, inject_faults: bool) -> Vec<LaneWatchdogInput> {
    let mut inputs = Vec::with_capacity(branches);
    for i in 0..branches {
        let dir = format!("src/pkg_{i:03}/");
        let file = format!("src/pkg_{i:03}/mod.rs");
        let mut tel = LaneWatchdogTelemetry::new(now_ms - ((i as u64 % 40) * 1_000));
        tel.branch = Some(format!("feat/lane-{i:03}"));
        tel.consecutive_retries = (i % 3) as u32;
        tel.record_file_edit(
            &file,
            &format!("h1-{i}"),
            now_ms - 45_000,
            DEFAULT_HASH_WINDOW_SIZE,
        );
        tel.record_file_edit(
            &file,
            &format!("h2-{i}"),
            now_ms - 30_000,
            DEFAULT_HASH_WINDOW_SIZE,
        );
        tel.record_file_edit(
            &file,
            &format!("h3-{i}"),
            now_ms - 15_000,
            DEFAULT_HASH_WINDOW_SIZE,
        );

        if inject_faults {
            match i % 10 {
                0 => {
                    tel.last_heartbeat_ms = now_ms - 60_000;
                }
                1 => {
                    tel.consecutive_retries = 3;
                }
                2 => {
                    tel.file_hash_history.clear();
                    tel.record_file_edit(
                        &file,
                        &format!("osc-a-{i}"),
                        now_ms - 40_000,
                        DEFAULT_HASH_WINDOW_SIZE,
                    );
                    tel.record_file_edit(
                        &file,
                        &format!("osc-b-{i}"),
                        now_ms - 30_000,
                        DEFAULT_HASH_WINDOW_SIZE,
                    );
                    tel.record_file_edit(
                        &file,
                        &format!("osc-a-{i}"),
                        now_ms - 20_000,
                        DEFAULT_HASH_WINDOW_SIZE,
                    );
                    tel.record_file_edit(
                        &file,
                        &format!("osc-b-{i}"),
                        now_ms - 10_000,
                        DEFAULT_HASH_WINDOW_SIZE,
                    );
                }
                3 => {
                    tel.touched_files
                        .insert(format!("src/other_{i:03}/drift.rs"));
                }
                _ => {}
            }
        } else if i % 10 == 0 {
            // Single intentional revert (A -> B -> A): must produce 0 false positives.
            tel.record_file_edit(
                &file,
                &format!("h2-{i}"),
                now_ms - 5_000,
                DEFAULT_HASH_WINDOW_SIZE,
            );
        }

        inputs.push(LaneWatchdogInput {
            subject_id: format!("agent-{i:03}"),
            branch: tel.branch.clone(),
            telemetry: tel,
            sparse_cone: vec![dir],
            lease_scopes: Vec::new(),
        });
    }
    inputs
}

fn main() {
    if let Err(err) = require_runtime_flag() {
        eprintln!("{err}");
        std::process::exit(2);
    }

    let now_ms = 2_000_000u64;
    let config = WatchdogConfig::default();

    println!("| Branches | Min Sweep (ms) | Flagged (Injected) | Normal False Positives |");
    println!("| ---: | ---: | ---: | ---: |");
    for branches in BRANCH_COUNTS {
        let faulty = build_workload(branches, now_ms, true);
        let normal = build_workload(branches, now_ms, false);
        let mut min_ms = f64::INFINITY;
        let mut flagged = 0usize;
        for _ in 0..ROUNDS {
            let t0 = Instant::now();
            let report = evaluate_lanes_sweep(black_box(&faulty), now_ms, &config).expect("sweep");
            let dt = t0.elapsed().as_secs_f64() * 1_000.0;
            if dt < min_ms {
                min_ms = dt;
            }
            flagged = report.flagged_lanes;
        }
        let fp_report = evaluate_lanes_sweep(&normal, now_ms, &config).expect("fp sweep");
        println!(
            "| {branches} | {min_ms:.4} | {flagged}/{branches} | {}/{branches} |",
            fp_report.flagged_lanes
        );
    }
}
