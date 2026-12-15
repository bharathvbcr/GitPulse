//! Dedicated placement quality, heap allocation, and visual diff benchmark
//! binary for [`LaneSolver`].
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --no-default-features --bench graph_placement -- --smoke`
//!
//! Additional flags:
//! * `--json <path>` (or `GITPULSE_BENCH_JSON_DIR`): write schema-1 JSON report
//! * `--emit-visuals <dir>`: emit bounded ASCII, SVG, and layout JSON snapshots
//! * `--window-start <n>` / `--window-size <n>`: configure bounded visual window
//!   (clamped to `1..=300`, default `120`)
//! * `--repo <path>` (or `GITPULSE_BENCH_MONOREPO_DIR`): evaluate Tier 3
//!   external monorepo checkout (nightly stress evaluation)
//! * `--max-commits <n>`: limit commits loaded from `--repo` (default `50000`)
//! * `--diff <before.json> <after.json> [--diff-out <dir>]`: compare two
//!   layout JSON snapshots and emit ASCII + SVG + JSON diffs without running
//!   the benchmark suite.

#[path = "../common/mod.rs"]
mod common;

mod allocator;
mod evaluator;
mod fixtures;
mod visual;

use std::path::{Path, PathBuf};
use std::time::Instant;

use common::{interleave, Case, Report, Sample};
use evaluator::{evaluate_placement, stability_churn};
use fixtures::{generate_many_worktree_history, load_committed_snapshot, load_git_repo_history};
use visual::{
    build_layout_snapshot, diff_snapshots, render_ascii, render_diff_ascii, render_diff_svg,
    render_svg, LayoutSnapshot, DEFAULT_WINDOW_ROWS,
};
use waylode_lib::graph::{LaneSolver, RawCommitNode, VisualCommitRow};

#[global_allocator]
static ALLOC: allocator::CountingAllocator = allocator::CountingAllocator;

const TIER2_SEED: u64 = 0x5761_796c_6f64_6531; // "Waylode1"
const TIER2_COMMITS: usize = 100_000;
const INCREMENTAL_DELTA: usize = 12;
const DEFAULT_MONOREPO_MAX_COMMITS: usize = 50_000;

struct PlacementCli {
    emit_visuals: Option<PathBuf>,
    window_start: usize,
    window_size: usize,
    repo: Option<PathBuf>,
    max_commits: usize,
    diff: Option<(PathBuf, PathBuf)>,
    diff_out: Option<PathBuf>,
}

impl PlacementCli {
    fn from_args() -> Self {
        let mut emit_visuals = None;
        let mut window_start = 0usize;
        let mut window_size = DEFAULT_WINDOW_ROWS;
        let mut repo = std::env::var_os("GITPULSE_BENCH_MONOREPO_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let mut max_commits = DEFAULT_MONOREPO_MAX_COMMITS;
        let mut diff = None;
        let mut diff_out = None;

        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--emit-visuals" => emit_visuals = args.next().map(PathBuf::from),
                "--window-start" => {
                    if let Some(val) = args.next() {
                        window_start = val.parse().expect("--window-start must be a usize");
                    }
                }
                "--window-size" => {
                    if let Some(val) = args.next() {
                        window_size = val.parse().expect("--window-size must be a usize");
                    }
                }
                "--repo" => repo = args.next().map(PathBuf::from),
                "--max-commits" => {
                    if let Some(val) = args.next() {
                        max_commits = val.parse().expect("--max-commits must be a usize");
                    }
                }
                "--diff" => {
                    let before = args
                        .next()
                        .map(PathBuf::from)
                        .expect("--diff requires <before.json> <after.json>");
                    let after = args
                        .next()
                        .map(PathBuf::from)
                        .expect("--diff requires <before.json> <after.json>");
                    diff = Some((before, after));
                }
                "--diff-out" => diff_out = args.next().map(PathBuf::from),
                _ => {}
            }
        }

        Self {
            emit_visuals,
            window_start,
            window_size,
            repo,
            max_commits,
            diff,
            diff_out,
        }
    }
}

fn run_diff_command(before_path: &Path, after_path: &Path, diff_out: Option<&Path>) {
    let read_snap = |path: &Path| -> LayoutSnapshot {
        let raw = std::fs::read_to_string(path)
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
        serde_json::from_str(&raw)
            .unwrap_or_else(|err| panic!("invalid layout snapshot {}: {err}", path.display()))
    };

    let before = read_snap(before_path);
    let after = read_snap(after_path);
    let diff = diff_snapshots(&before, &after);
    let ascii = render_diff_ascii(&before, &after, &diff);
    let svg = render_diff_svg(&before, &after, &diff);

    if let Some(out_dir) = diff_out {
        std::fs::create_dir_all(out_dir).expect("create diff output directory");
        let slug = diff.fixture.replace([' ', '/'], "_");
        std::fs::write(out_dir.join(format!("{slug}.diff.ascii.txt")), &ascii)
            .expect("write ASCII diff");
        std::fs::write(out_dir.join(format!("{slug}.diff.svg")), &svg).expect("write SVG diff");
        std::fs::write(
            out_dir.join(format!("{slug}.diff.json")),
            serde_json::to_string_pretty(&diff).expect("serialize diff JSON") + "\n",
        )
        .expect("write diff JSON");
        println!(
            "graph_placement diff: wrote {} (lane_changes={}, edge_changes={}, Δcrossings={:+})",
            out_dir.display(),
            diff.lane_changes,
            diff.edge_changes,
            diff.delta_crossings
        );
    } else {
        print!("{ascii}");
    }
}

fn emit_visual_artifacts(
    out_dir: &Path,
    fixture: &str,
    rows: &[VisualCommitRow],
    window_start: usize,
    window_size: usize,
) {
    std::fs::create_dir_all(out_dir).expect("create visual output directory");
    let snap = build_layout_snapshot(fixture, rows, window_start, window_size);
    let ascii = render_ascii(&snap);
    let svg = render_svg(&snap);
    let slug = fixture.replace([' ', '/'], "_");

    std::fs::write(out_dir.join(format!("{slug}.ascii.txt")), ascii).expect("write ASCII snapshot");
    std::fs::write(out_dir.join(format!("{slug}.svg")), svg).expect("write SVG snapshot");
    std::fs::write(
        out_dir.join(format!("{slug}.layout.json")),
        serde_json::to_string_pretty(&snap).expect("serialize layout snapshot") + "\n",
    )
    .expect("write layout snapshot JSON");
}

/// Builds a benchmark [`Case`] that measures wall-clock solve time, exact
/// allocation counts (`peak_live_bytes`, `total_alloc_bytes`, `alloc_count`),
/// placement quality metrics, and incremental `stability_churn` against a
/// pre-solved prior window `before_rows`.
fn placement_case<'a>(
    name: &str,
    commits: &'a [RawCommitNode],
    before_rows: &'a [VisualCommitRow],
) -> Case<'a> {
    Case::new(name, move || {
        allocator::reset();
        let started = Instant::now();
        let rows = LaneSolver::new(12).solve(commits);
        let elapsed = started.elapsed();
        let alloc = allocator::snapshot();
        std::hint::black_box(&rows);

        let metrics = evaluate_placement(&rows);
        let churn = stability_churn(before_rows, &rows);

        Sample::default()
            .elapsed(elapsed)
            .counter("rows", metrics.rows)
            .counter("connections", metrics.connections)
            .counter("merges", metrics.merges)
            .counter("roots", metrics.roots)
            .counter("dangling", metrics.dangling)
            .counter("crossings", metrics.crossings)
            .counter("total_lanes", metrics.total_lanes)
            .counter("max_width", metrics.max_width)
            .counter("mean_width_milli", metrics.mean_width_milli)
            .counter("edge_length", metrics.edge_length)
            .counter("mean_edge_length_milli", metrics.mean_edge_length_milli)
            .counter("edge_bends", metrics.edge_bends)
            .counter("stability_churn", churn)
            .counter("peak_live_bytes", alloc.peak_live_bytes)
            .counter("total_alloc_bytes", alloc.total_alloc_bytes)
            .counter("alloc_count", alloc.alloc_count)
            .metric("mean_width", metrics.mean_width)
    })
}

/// Builds a benchmark [`Case`] measuring an incremental update: solving the
/// prior window (`commits[delta..]`) and then solving the updated window
/// (`commits[..]`) with new commits prepended, reporting exact allocation
/// costs and `stability_churn` for the incremental step.
fn incremental_update_case<'a>(
    name: &str,
    commits: &'a [RawCommitNode],
    before_rows: &'a [VisualCommitRow],
) -> Case<'a> {
    Case::new(name, move || {
        allocator::reset();
        let started = Instant::now();
        let after_rows = LaneSolver::new(12).solve(commits);
        let elapsed = started.elapsed();
        let alloc = allocator::snapshot();
        std::hint::black_box(&after_rows);

        let metrics = evaluate_placement(&after_rows);
        let churn = stability_churn(before_rows, &after_rows);

        Sample::default()
            .elapsed(elapsed)
            .counter("rows", metrics.rows)
            .counter("connections", metrics.connections)
            .counter("crossings", metrics.crossings)
            .counter("max_width", metrics.max_width)
            .counter("mean_width_milli", metrics.mean_width_milli)
            .counter("edge_bends", metrics.edge_bends)
            .counter("stability_churn", churn)
            .counter("peak_live_bytes", alloc.peak_live_bytes)
            .counter("total_alloc_bytes", alloc.total_alloc_bytes)
            .counter("alloc_count", alloc.alloc_count)
            .metric("mean_width", metrics.mean_width)
    })
}

fn prior_slice(commits: &[RawCommitNode]) -> &[RawCommitNode] {
    let delta = INCREMENTAL_DELTA.min(commits.len() / 10);
    &commits[delta..]
}

fn main() {
    let cli = PlacementCli::from_args();
    if let Some((before, after)) = &cli.diff {
        run_diff_command(before, after, cli.diff_out.as_deref());
        return;
    }

    let mut report = Report::new("graph_placement");
    let tier1_samples = report.opts.samples(15);
    let tier1_warmup = report.opts.warmup(2);
    let tier2_samples = report.opts.samples(5);
    let tier2_warmup = report.opts.warmup(1);
    let tier3_samples = report.opts.samples(5);
    let tier3_warmup = report.opts.warmup(1);

    // ---- Tier 1: Committed anonymized real-history DAG snapshots
    let gitpulse_real = load_committed_snapshot("gitpulse_real.dag");
    let tangled_oss = load_committed_snapshot("tangled_oss.dag");

    let gitpulse_prior = LaneSolver::new(12).solve(prior_slice(&gitpulse_real));
    let tangled_prior = LaneSolver::new(12).solve(prior_slice(&tangled_oss));

    // ---- Tier 2: Deterministic 100k-commit many-worktree synthetic history
    let (synthetic_100k, synth_stats) = generate_many_worktree_history(TIER2_COMMITS, TIER2_SEED);
    let synthetic_prior = LaneSolver::new(12).solve(prior_slice(&synthetic_100k));

    let tier1_cases = vec![
        placement_case("tier1 gitpulse_real", &gitpulse_real, &gitpulse_prior),
        incremental_update_case(
            "tier1 gitpulse_real incremental",
            &gitpulse_real,
            &gitpulse_prior,
        ),
        placement_case("tier1 tangled_oss", &tangled_oss, &tangled_prior),
        incremental_update_case(
            "tier1 tangled_oss incremental",
            &tangled_oss,
            &tangled_prior,
        ),
    ];
    let tier1_rows = interleave(tier1_cases, tier1_samples, tier1_warmup);

    let tier2_cases = vec![
        placement_case("tier2 synthetic_100k", &synthetic_100k, &synthetic_prior),
        incremental_update_case(
            "tier2 synthetic_100k incremental",
            &synthetic_100k,
            &synthetic_prior,
        ),
    ];
    let tier2_rows = interleave(tier2_cases, tier2_samples, tier2_warmup);

    // ---- Tier 3: Optional CI-cached treeless monorepo clone (nightly only)
    let tier3_rows = if let Some(repo_path) = &cli.repo {
        match load_git_repo_history(repo_path, cli.max_commits) {
            Ok(monorepo_commits) if !monorepo_commits.is_empty() => {
                report.note(format!(
                    "tier3 monorepo loaded {} commits from {}",
                    monorepo_commits.len(),
                    repo_path.display()
                ));
                let monorepo_prior = LaneSolver::new(12).solve(prior_slice(&monorepo_commits));
                let cases = vec![
                    placement_case("tier3 monorepo", &monorepo_commits, &monorepo_prior),
                    incremental_update_case(
                        "tier3 monorepo incremental",
                        &monorepo_commits,
                        &monorepo_prior,
                    ),
                ];
                Some(interleave(cases, tier3_samples, tier3_warmup))
            }
            Ok(_) => {
                report.note(format!(
                    "tier3 monorepo at {} returned 0 commits; skipped",
                    repo_path.display()
                ));
                None
            }
            Err(err) => {
                report.note(format!("tier3 monorepo skipped: {err}"));
                None
            }
        }
    } else {
        None
    };

    // Emit bounded visual snapshots (ASCII + SVG + layout JSON) if requested.
    if let Some(visual_dir) = &cli.emit_visuals {
        let gitpulse_solved = LaneSolver::new(12).solve(&gitpulse_real);
        let tangled_solved = LaneSolver::new(12).solve(&tangled_oss);
        let synthetic_solved = LaneSolver::new(12).solve(&synthetic_100k);

        emit_visual_artifacts(
            visual_dir,
            "gitpulse_real",
            &gitpulse_solved,
            cli.window_start,
            cli.window_size,
        );
        emit_visual_artifacts(
            visual_dir,
            "tangled_oss",
            &tangled_solved,
            cli.window_start,
            cli.window_size,
        );
        emit_visual_artifacts(
            visual_dir,
            "synthetic_100k",
            &synthetic_solved,
            cli.window_start,
            cli.window_size,
        );
        report.note(format!(
            "emitted bounded ASCII/SVG/JSON visuals (window {}..{}) to {}",
            cli.window_start,
            cli.window_start + cli.window_size.clamp(1, visual::MAX_WINDOW_ROWS),
            visual_dir.display()
        ));
    }

    report.note(format!(
        "tier2 synthetic_100k topology: octopus={} criss_cross={} orphan_roots={} grafts={} shallow={}",
        synth_stats.octopus_merges,
        synth_stats.criss_cross_pairs,
        synth_stats.orphan_roots,
        synth_stats.grafts,
        synth_stats.shallow_boundaries
    ));
    report.extend(tier1_rows);
    report.extend(tier2_rows);
    if let Some(rows) = tier3_rows {
        report.extend(rows);
    }
    report.finish();
}
