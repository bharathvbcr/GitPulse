// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Multi-agent fleet coordination benchmark across 10, 50, and 100 concurrent branches.
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench fleet_coordination -- --smoke --json /tmp/fleet.json`
//!
//! Measures Waylode's end-to-end fleet coordination workflow against a local-first
//! plain-Git baseline inside the shared interleaved min-of-N harness (`benches/common`):
//! 1. Hermetic fixture setup at 10, 50, and 100 materialized worktrees (no 6-worktree cap):
//!    - Waylode arm: `engine::worktree::add_worktree_cached` with `CacheSelection`.
//!    - Plain-Git arm: `git worktree add` plus manual ignored-cache copy in a separate TempDir.
//! 2. Deterministic conflict seeding: a fixed share of branches touch disjoint lane files
//!    and a fixed share edit overlapping `shared/hot_{0,1}.rs` lines (both committed and
//!    dirty in their worktrees) so both arms face real merge contention.
//! 3. Production session attribution (`GitWriter::commit_files_with_session` +
//!    `provenance::freshness_batch`) without synthetic `write_session_note` pre-seeding.
//! 4. Pre-land collision radar (`insights::collision_risk`, `insights::collision_for_path`,
//!    `engine::agent_bus::scan_parallel_agent_radar`) and `agent_bus` lane updates.
//! 5. Real cumulative landing onto `refs/heads/fleet/target` (reset outside the timed span
//!    via `Sample::elapsed`):
//!    - Waylode arm: `LandQueueRegistry::submit_batch` (atomic CAS + conflict isolation).
//!    - Plain-Git arm: sequential `git merge-tree --write-tree` + `git commit-tree` +
//!      `git update-ref`.
//! 6. Cross-platform process + child CPU time (`cpu_ms`), RSS (`rss_kib`), per-arm
//!    `disk_bytes`, and structured interleaved null A/A `noise_floor_ns`.
//!
//! ## Native Rust Competitor Runner (`--competitor` / `GITPULSE_BENCH_COMPETITOR_TOOL`)
//!
//! Passing `--competitor <git-town|wt|gtr|plain-git|auto>` or setting
//! `GITPULSE_BENCH_COMPETITOR_TOOL` interleaves a local plain-Git OSS competitor
//! natively inside the same `interleave(cases, rounds, warmup)` schedule as the
//! core Waylode and plain-Git arms — with zero Node.js wrapper overhead and
//! identical `RUSAGE_SELF + RUSAGE_CHILDREN` CPU, RSS, and disk accounting.
//! Competitor rows are serialized under top-level `competitor_rows` (via
//! `Report::extend_competitor`) so `rows` stays strictly reserved for the 6 gated
//! core rows and `--strict-new` stays compatible.
//!
//! Optional `--competitor-json <path>` / `GITPULSE_BENCH_COMPETITOR_JSON` and
//! `--competitor-markdown <path>` / `GITPULSE_BENCH_COMPETITOR_MD` emit
//! `fleet_competitor_oss.json` and `fleet_competitor_oss.md` directly from the
//! single interleaved run.

mod common;
mod fleet_common;
mod fleet_competitor;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::fixture::count_git_processes;
use common::{
    cpu_delta_ms, cpu_snapshot, dir_size_bytes, host_snapshot, interleave,
    measure_null_aa_noise_floor_ns, process_rss_kib, Case, Report, Sample,
};
use fleet_common::{
    build_plain_git_fixture, build_waylode_fixture, reset_target_ref, run_plain_git_arm,
    run_waylode_arm, FleetArmFixture, FLEET_SIZES, TARGET_BRANCH,
};
use fleet_competitor::{
    build_competitor_report_json, discover_fleet_oss_tools, run_competitor_landing,
    select_competitor_tool, write_competitor_reports,
};
use waylode_lib::engine::git_cli::git_text;
use waylode_lib::procguard::LockedSpawn;

#[derive(serde::Deserialize)]
struct CompetitorAdapterResult {
    setup_steps: u64,
    time_to_merged_ms: f64,
    landed_branches: u64,
    lost_or_conflicting_work: u64,
    collisions_caught_before_landing: u64,
    cpu_ms: f64,
    rss_kib: f64,
    disk_bytes: f64,
}

#[derive(Default)]
struct CompetitorOpts {
    tool: Option<String>,
    json_path: Option<PathBuf>,
    markdown_path: Option<PathBuf>,
    legacy_cmd: Option<String>,
}

impl CompetitorOpts {
    fn from_args_and_env() -> Self {
        let mut tool = None;
        let mut json_path = None;
        let mut markdown_path = None;
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--competitor" | "--tool" => tool = args.next(),
                "--competitor-json" => json_path = args.next().map(PathBuf::from),
                "--competitor-markdown" | "--competitor-md" => {
                    markdown_path = args.next().map(PathBuf::from)
                }
                _ => {}
            }
        }
        if tool.is_none() {
            tool = std::env::var("GITPULSE_BENCH_COMPETITOR_TOOL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        }
        if json_path.is_none() {
            json_path = std::env::var_os("GITPULSE_BENCH_COMPETITOR_JSON")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
        }
        if markdown_path.is_none() {
            markdown_path = std::env::var_os("GITPULSE_BENCH_COMPETITOR_MD")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
        }
        let legacy_cmd = std::env::var("GITPULSE_BENCH_COMPETITOR_CMD")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Self {
            tool,
            json_path,
            markdown_path,
            legacy_cmd,
        }
    }
}

fn main() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let run_started = Instant::now();
    let host_start = host_snapshot();
    // A program outside the crate cannot mark a landing as Waylode's own, so a
    // Manvi on this machine would judge it as anyone's commands and refuse it.
    // Measured without one, so the rows mean the same on every machine.
    let env_serial = common::env::env_serial();
    let _without_manvi = common::env::bind_env(&env_serial)
        .set(
            "WAYLODE_MANVI_BIN",
            std::env::temp_dir().join("no-manvi-for-this-bench"),
        )
        .remove("GITPULSE_MANVI_BIN");
    let mut report = Report::new("fleet_coordination");
    report.note("gate: measured without a Manvi");
    let rounds = report.opts.samples(5);
    let warmup = report.opts.warmup(1);
    let comp_opts = CompetitorOpts::from_args_and_env();

    let (tools_detected, native_competitor) = if let Some(ref requested) = comp_opts.tool {
        let detected = discover_fleet_oss_tools();
        let selected = select_competitor_tool(requested, &detected).unwrap_or_else(|e| {
            panic!("invalid fleet competitor configuration: {e}");
        });
        report.note(format!(
            "competitor: native Rust runner tool={} (requested={}, fallback={})",
            selected.tool.as_str(),
            selected.requested,
            selected.fallback
        ));
        (detected, Some(selected))
    } else {
        (Vec::new(), None)
    };
    let legacy_competitor_cmd = if native_competitor.is_none() {
        comp_opts.legacy_cmd.clone()
    } else {
        None
    };

    struct ScalePair {
        branches: usize,
        waylode: FleetArmFixture,
        plain_git: FleetArmFixture,
        noise_floor_ns: f64,
    }

    let scales: Vec<ScalePair> = FLEET_SIZES
        .iter()
        .map(|&n| {
            let waylode = build_waylode_fixture(n, false);
            let plain_git = build_plain_git_fixture(n);
            let noise_floor_ns = measure_null_aa_noise_floor_ns(
                || {
                    let _ = git_text(&plain_git.main, &["rev-parse", "HEAD"])
                        .expect("null A/A rev-parse");
                },
                rounds,
                warmup,
            )
            .max(1.0);
            report.note(format!(
                "fixture_{n}_branches: waylode(wt={}, setup={:.1}ms, steps={}, disk_bytes={}) \
                 plain_git(wt={}, setup={:.1}ms, steps={}, disk_bytes={}) noise_floor_ms={:.3}",
                waylode.worktrees.len(),
                waylode.setup_ms,
                waylode.setup_steps,
                waylode.disk_bytes,
                plain_git.worktrees.len(),
                plain_git.setup_ms,
                plain_git.setup_steps,
                plain_git.disk_bytes,
                noise_floor_ns / 1_000_000.0
            ));
            ScalePair {
                branches: n,
                waylode,
                plain_git,
                noise_floor_ns,
            }
        })
        .collect();

    // Measure deterministic git process counts for Waylode in one untimed pass.
    let mut waylode_git_procs: Vec<u64> = Vec::with_capacity(scales.len());
    for pair in &scales {
        let (_, w_procs) = count_git_processes(|| run_waylode_arm(&pair.waylode, false));
        waylode_git_procs.push(w_procs);
    }

    // Build interleaved cases across all 10, 50, and 100-branch Waylode, plain-Git,
    // and (when configured) local plain-Git OSS competitor arms in one schedule.
    let has_competitor = native_competitor.is_some() || legacy_competitor_cmd.is_some();
    let cases_per_scale = if has_competitor { 3 } else { 2 };
    let mut cases: Vec<Case<'_>> = Vec::with_capacity(scales.len() * cases_per_scale);
    for (idx, pair) in scales.iter().enumerate() {
        let n = pair.branches;
        let w_procs = waylode_git_procs[idx];
        let branches_u64 = n as u64;
        let noise_floor_ns = pair.noise_floor_ns;
        let w_disk = dir_size_bytes(pair.waylode._tmp.path()) as f64;
        let p_disk = dir_size_bytes(pair.plain_git._tmp.path()) as f64;
        let w_setup_steps = pair.waylode.setup_steps;
        let p_setup_steps = pair.plain_git.setup_steps;
        let w_setup_ms = pair.waylode.setup_ms;
        let p_setup_ms = pair.plain_git.setup_ms;
        let w_worktrees = pair.waylode.worktrees.len() as u64;
        let p_worktrees = pair.plain_git.worktrees.len() as u64;

        cases.push(Case::new(format!("waylode_{n}_branches"), move || {
            let o = run_waylode_arm(&pair.waylode, false);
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
                .counter("git_processes", w_procs)
                .metric("setup_ms", w_setup_ms)
                .metric_if_measured("cpu_ms", o.cpu_ms)
                .metric_if_measured("rss_kib", process_rss_kib())
                .metric("disk_bytes", w_disk)
                .metric("noise_floor_ns", noise_floor_ns)
        }));

        cases.push(Case::new(format!("plain_git_{n}_branches"), move || {
            let o = run_plain_git_arm(&pair.plain_git);
            Sample::default()
                .elapsed(o.elapsed)
                .counter("branches", branches_u64)
                .counter("worktrees", p_worktrees)
                .counter("setup_steps", p_setup_steps)
                .counter(
                    "collisions_caught_before_landing",
                    o.collisions_caught_before_landing,
                )
                .counter("landed_branches", o.landed_branches)
                .counter("lost_or_conflicting_work", o.lost_or_conflicting_work)
                .counter("git_processes", o.git_processes)
                .metric("setup_ms", p_setup_ms)
                .metric_if_measured("cpu_ms", o.cpu_ms)
                .metric_if_measured("rss_kib", process_rss_kib())
                .metric("disk_bytes", p_disk)
                .metric("noise_floor_ns", noise_floor_ns)
        }));

        if let Some(ref selection) = native_competitor {
            let tool = selection.tool;
            let tool_slug = tool.slug();
            let base_sha = pair.plain_git.base_sha.clone();
            let main_dir = pair.plain_git.main.clone();
            cases.push(
                Case::new(format!("competitor_{tool_slug}_{n}_branches"), move || {
                    reset_target_ref(&main_dir, &base_sha);
                    let o = run_competitor_landing(&main_dir, n, TARGET_BRANCH, tool);
                    Sample::default()
                        .elapsed(o.elapsed)
                        .counter("branches", branches_u64)
                        .counter("worktrees", p_worktrees)
                        .counter("setup_steps", o.setup_steps)
                        .counter("landed_branches", o.landed_branches)
                        .counter("lost_or_conflicting_work", o.lost_or_conflicting_work)
                        .counter(
                            "collisions_caught_before_landing",
                            o.collisions_caught_before_landing,
                        )
                        .metric_if_measured("cpu_ms", o.cpu_ms)
                        .metric_if_measured("rss_kib", o.rss_kib)
                        .metric("disk_bytes", o.disk_bytes as f64)
                        .metric("noise_floor_ns", noise_floor_ns)
                })
                .ungated(),
            );
        } else if let Some(ref cmd) = legacy_competitor_cmd {
            let cmd_clone = cmd.clone();
            let repo = pair.plain_git.repo_str().to_string();
            let base_sha = pair.plain_git.base_sha.clone();
            let main_dir = pair.plain_git.main.clone();
            let branches_arg = n.to_string();
            cases.push(
                Case::new(format!("competitor_{n}_branches"), move || {
                    reset_target_ref(&main_dir, &base_sha);
                    let mut parts = cmd_clone.split_whitespace();
                    let program = parts
                        .next()
                        .expect("GITPULSE_BENCH_COMPETITOR_CMD must not be empty");
                    let extra_args: Vec<&str> = parts.collect();
                    let cpu_before = cpu_snapshot();
                    let started = Instant::now();
                    let out = std::process::Command::new(program)
                        .args(&extra_args)
                        .args([
                            "--adapter",
                            "--repo",
                            &repo,
                            "--branches",
                            &branches_arg,
                            "--target",
                            TARGET_BRANCH,
                        ])
                        .output_locked()
                        .expect("spawn GITPULSE_BENCH_COMPETITOR_CMD");
                    let wall = started.elapsed();
                    let fallback_cpu_ms = cpu_delta_ms(cpu_before, cpu_snapshot());
                    assert!(
                        out.status.success(),
                        "competitor command failed: {}",
                        String::from_utf8_lossy(&out.stderr)
                    );
                    let parsed: CompetitorAdapterResult = serde_json::from_slice(&out.stdout)
                        .unwrap_or_else(|e| {
                            panic!(
                                "GITPULSE_BENCH_COMPETITOR_CMD must emit adapter JSON ({e}); stdout={}",
                                String::from_utf8_lossy(&out.stdout)
                            )
                        });
                    let elapsed = if parsed.time_to_merged_ms > 0.0 {
                        Duration::from_secs_f64(parsed.time_to_merged_ms / 1_000.0)
                    } else {
                        wall
                    };
                    // Always prefer RUSAGE_CHILDREN accounting when it exceeds
                    // a parent-only adapter figure, which alone is no measurement.
                    let cpu_ms = fallback_cpu_ms.map(|ms| ms.max(parsed.cpu_ms));
                    let rss_kib = if parsed.rss_kib > 0.0 {
                        Some(parsed.rss_kib)
                    } else {
                        process_rss_kib()
                    };
                    let disk_bytes = if parsed.disk_bytes > 0.0 {
                        parsed.disk_bytes
                    } else {
                        p_disk
                    };
                    Sample::default()
                        .elapsed(elapsed)
                        .counter("branches", branches_u64)
                        .counter("setup_steps", parsed.setup_steps)
                        .counter("landed_branches", parsed.landed_branches)
                        .counter("lost_or_conflicting_work", parsed.lost_or_conflicting_work)
                        .counter(
                            "collisions_caught_before_landing",
                            parsed.collisions_caught_before_landing,
                        )
                        .metric_if_measured("cpu_ms", cpu_ms)
                        .metric_if_measured("rss_kib", rss_kib)
                        .metric("disk_bytes", disk_bytes)
                        .metric("noise_floor_ns", noise_floor_ns)
                })
                .ungated(),
            );
        }
    }

    let all_rows = interleave(cases, rounds, warmup);
    let (comp_rows, core_rows): (Vec<_>, Vec<_>) = all_rows
        .into_iter()
        .partition(|row| row.name.starts_with("competitor_"));

    if let Some(ref selection) = native_competitor {
        if comp_opts.json_path.is_some() || comp_opts.markdown_path.is_some() {
            let waylode_refs: Vec<_> = core_rows
                .iter()
                .filter(|r| r.name.starts_with("waylode_"))
                .collect();
            let comp_refs: Vec<_> = comp_rows.iter().collect();
            let comp_report = build_competitor_report_json(
                &FLEET_SIZES,
                report.opts.smoke,
                run_started.elapsed().as_secs_f64(),
                selection,
                &tools_detected,
                &waylode_refs,
                &comp_refs,
                host_start,
            );
            write_competitor_reports(
                comp_opts.json_path.as_deref(),
                comp_opts.markdown_path.as_deref(),
                &comp_report,
            );
        }
    }

    report.extend(core_rows);
    if !comp_rows.is_empty() {
        report.extend_competitor(comp_rows);
    }

    report.finish();
}
