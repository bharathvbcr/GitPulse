// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Production-fidelity multi-agent fleet coordination benchmark across 10, 50,
//! and 100 concurrent branches.
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench fleet_coordination_production -- --smoke --json /tmp/fleet_production.json`
//!
//! Unlike `fleet_coordination` (which calls
//! `run_process_with_unlimited_spawn_rate()` and sets `verify_in_scratch = false`
//! for fast unthrottled Tier 1 micro-benchmarking), this binary runs in an
//! isolated process with:
//! - Production `SpawnGate` token-bucket throttling active (`SPAWN_BURST = 192`,
//!   `SPAWN_PER_SEC = 8` from `engine::process::gate`).
//! - `LandRequest::verify_in_scratch = true` backed by a deterministic local
//!   `.waylode/ci.toml` + `Makefile` (`make verify`) verification hook.
//! - Zero shared process state with unthrottled micro-benchmark rows.

mod common;
mod fleet_common;

use common::fixture::count_git_processes;
use common::{
    dir_size_bytes, interleave, measure_null_aa_noise_floor_ns, process_rss_kib, Case, Report,
    Sample,
};
use fleet_common::{build_waylode_fixture, run_waylode_arm, FleetArmFixture, FLEET_SIZES};
use waylode_lib::engine::git_cli::git_text;

const PRODUCTION_SPAWN_BURST: u64 = 192;
const PRODUCTION_SPAWN_PER_SEC: u64 = 8;

fn main() {
    // Intentionally omit `run_process_with_unlimited_spawn_rate()` so the
    // production `SpawnGate` (SPAWN_BURST = 192, SPAWN_PER_SEC = 8) stays
    // active across all 10, 50, and 100-branch measurements.
    let env_serial = common::env::env_serial();
    let _without_manvi = common::env::bind_env(&env_serial)
        .set(
            "WAYLODE_MANVI_BIN",
            std::env::temp_dir().join("no-manvi-for-this-bench"),
        )
        .remove("GITPULSE_MANVI_BIN");

    let mut report = Report::new("fleet_coordination_production");
    report.note("gate: measured without a Manvi");
    report.note(format!(
        "production_fidelity: spawn_gate_active=true (SPAWN_BURST={PRODUCTION_SPAWN_BURST}, SPAWN_PER_SEC={PRODUCTION_SPAWN_PER_SEC}), verify_in_scratch=true (make verify)"
    ));

    // Throttled 50- and 100-branch rounds are paced by SpawnGate (~72s and ~154s
    // per round). Keep smoke runs bounded at 2 rounds with 0 warmup so hosted CI
    // stays well within timeout while still capturing interleaved min-of-N.
    let rounds = if report.opts.smoke {
        2
    } else {
        report.opts.samples(3)
    };
    let warmup = if report.opts.smoke {
        0
    } else {
        report.opts.warmup(1)
    };

    struct ScaleFixture {
        branches: usize,
        waylode: FleetArmFixture,
        noise_floor_ns: f64,
    }

    let scales: Vec<ScaleFixture> = FLEET_SIZES
        .iter()
        .map(|&n| {
            let waylode = build_waylode_fixture(n, true);
            let noise_floor_ns = measure_null_aa_noise_floor_ns(
                || {
                    let _ = git_text(&waylode.main, &["rev-parse", "HEAD"])
                        .expect("null A/A rev-parse");
                },
                rounds.max(3),
                1,
            )
            .max(1.0);
            report.note(format!(
                "fixture_{n}_branches: waylode_production(wt={}, setup={:.1}ms, steps={}, disk_bytes={}) noise_floor_ms={:.3}",
                waylode.worktrees.len(),
                waylode.setup_ms,
                waylode.setup_steps,
                waylode.disk_bytes,
                noise_floor_ns / 1_000_000.0
            ));
            ScaleFixture {
                branches: n,
                waylode,
                noise_floor_ns,
            }
        })
        .collect();

    let mut cases: Vec<Case<'_>> = Vec::with_capacity(scales.len());
    for scale in &scales {
        let n = scale.branches;
        let branches_u64 = n as u64;
        let noise_floor_ns = scale.noise_floor_ns;
        let w_disk = dir_size_bytes(scale.waylode._tmp.path()) as f64;
        let w_setup_steps = scale.waylode.setup_steps;
        let w_setup_ms = scale.waylode.setup_ms;
        let w_worktrees = scale.waylode.worktrees.len() as u64;

        cases.push(Case::new(
            format!("waylode_production_{n}_branches"),
            move || {
                let (o, git_procs) = count_git_processes(|| run_waylode_arm(&scale.waylode, true));
                Sample::default()
                    .elapsed(o.elapsed)
                    .counter("branches", branches_u64)
                    .counter("worktrees", w_worktrees)
                    .counter("setup_steps", w_setup_steps)
                    .counter("attributed_commits", o.attributed_commits)
                    .counter(
                        "collisions_caught_before_landing",
                        o.collisions_caught_before_landing,
                    )
                    .counter("lanes_updated", o.lanes_updated)
                    .counter("landed_branches", o.landed_branches)
                    .counter("lost_or_conflicting_work", o.lost_or_conflicting_work)
                    .counter("verify_in_scratch", 1)
                    .counter("spawn_gate_burst", PRODUCTION_SPAWN_BURST)
                    .counter("spawn_gate_per_sec", PRODUCTION_SPAWN_PER_SEC)
                    // Under production SpawnGate throttling + verify_in_scratch, batch
                    // coalescing varies across rounds so spawned git process count is a metric.
                    .metric("git_processes", git_procs as f64)
                    .metric("setup_ms", w_setup_ms)
                    .metric_if_measured("cpu_ms", o.cpu_ms)
                    .metric_if_measured("rss_kib", process_rss_kib())
                    .metric("disk_bytes", w_disk)
                    .metric("noise_floor_ns", noise_floor_ns)
            },
        ));
    }

    let rows = interleave(cases, rounds, warmup);
    report.extend(rows);
    report.finish();
}
