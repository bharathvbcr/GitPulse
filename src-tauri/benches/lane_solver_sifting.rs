//! Baseline (Pass 2 greedy) vs. Pass 2b width-bounded Sugiyama column sifting
//! benchmark across real repositories and a 100k-commit synthetic history.
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench lane_solver_sifting`
//! (`-- --smoke` for 3 samples, `-- --json <path>` for the JSON report).
//!
//! Reports crossings, total lanes, `mean_w`, `peak_w`, `hspan`, bends,
//! layout stability, solver time, and estimated layout memory for each fixture.

mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use common::{interleave, Case, Report, Sample};
use waylode_lib::graph::{
    LaneConnection, LaneSolver, MainlineHint, RawCommitNode, VisualCommitRow,
};
use waylode_lib::procguard::LockedSpawn;

const REAL_WINDOW_LIMIT: usize = 5_000;
const SYNTH_COMMITS: usize = 100_000;
const STABILITY_SHIFT: usize = 50;

struct Fixture {
    name: String,
    commits: Vec<RawCommitNode>,
    hint: MainlineHint,
}

#[derive(Clone, Copy, Debug)]
struct LayoutMetrics {
    crossings: u64,
    total_lanes: u32,
    peak_w: u32,
    mean_w: f64,
    hspan: u64,
    bends: u64,
    stability: f64,
    memory_bytes: u64,
}

fn git_stdout(repo: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output_locked()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn load_repo_fixture(name: &str, repo: &Path, max_commits: usize) -> Option<Fixture> {
    if !repo.join(".git").exists() {
        return None;
    }
    let limit = max_commits.to_string();
    let log = git_stdout(
        repo,
        &[
            "log",
            "--all",
            "--topo-order",
            "-n",
            &limit,
            "--format=%H%x01%P%x01%ct%x01%an%x01%ae%x01%s",
        ],
    )?;
    let mut commits = Vec::new();
    for line in log.lines() {
        let mut parts = line.splitn(6, '\x01');
        let Some(id) = parts.next() else {
            continue;
        };
        let parents_raw = parts.next().unwrap_or("");
        let ts_raw = parts.next().unwrap_or("0");
        let author_name = parts.next().unwrap_or("");
        let author_email = parts.next().unwrap_or("");
        let summary = parts.next().unwrap_or("");
        let parent_ids = if parents_raw.is_empty() {
            Vec::new()
        } else {
            parents_raw.split(' ').map(String::from).collect()
        };
        commits.push(RawCommitNode {
            id: id.to_string(),
            parent_ids,
            timestamp: ts_raw.parse().unwrap_or(0),
            author_name: author_name.to_string(),
            author_email: author_email.to_string(),
            summary: summary.to_string(),
        });
    }
    if commits.is_empty() {
        return None;
    }
    let fallback_tip = git_stdout(repo, &["rev-parse", "HEAD"]).map(|s| s.trim().to_string());
    let mut branch_tips = Vec::new();
    if let Some(main_sha) = git_stdout(repo, &["rev-parse", "--verify", "refs/heads/main"]) {
        let trimmed = main_sha.trim();
        if !trimmed.is_empty() {
            branch_tips.push(trimmed.to_string());
        }
    }
    Some(Fixture {
        name: name.to_string(),
        commits,
        hint: MainlineHint {
            branch_tips,
            fallback_tip,
        },
    })
}

/// Deterministic 100k-commit synthetic multi-branch history with forks, merges,
/// and overlapping feature branches.
fn synth_100k_fixture() -> Fixture {
    let mut commits = Vec::with_capacity(SYNTH_COMMITS);
    let mut rng: u64 = 0xDEAD_BEEF_CAFE_BABE;
    let mut next_rng = || -> u64 {
        rng = rng
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        rng >> 16
    };
    for i in 0..SYNTH_COMMITS {
        let mut parent_ids = Vec::new();
        if i + 1 < SYNTH_COMMITS {
            let p1 = if i % 7 == 0 && i + 25 < SYNTH_COMMITS {
                i + 1 + (next_rng() as usize % 20)
            } else {
                i + 1
            };
            parent_ids.push(format!("c{p1}"));
            if next_rng() % 100 < 15 && i + 50 < SYNTH_COMMITS {
                let p2 = i + 2 + (next_rng() as usize % 45);
                if p2 != p1 && p2 < SYNTH_COMMITS {
                    parent_ids.push(format!("c{p2}"));
                }
            }
        }
        commits.push(RawCommitNode {
            id: format!("c{i}"),
            parent_ids,
            timestamp: (SYNTH_COMMITS - i) as i64,
            author_name: "Bench".to_string(),
            author_email: "bench@example.com".to_string(),
            summary: format!("commit {i}"),
        });
    }
    Fixture {
        name: "Synth-100k".to_string(),
        commits,
        hint: MainlineHint::default(),
    }
}

fn estimate_memory_bytes(rows: &[VisualCommitRow]) -> u64 {
    let mut bytes = std::mem::size_of_val(rows);
    for r in rows {
        bytes += r.id.capacity();
        bytes += r.summary.capacity();
        bytes += r.author_name.capacity();
        bytes += r.author_email.capacity();
        bytes += r.parent_ids.capacity() * std::mem::size_of::<String>();
        for p in &r.parent_ids {
            bytes += p.capacity();
        }
        bytes += r.active_lanes.capacity() * std::mem::size_of::<u32>();
        bytes += r.active_lane_colors.capacity() * std::mem::size_of::<u32>();
        bytes += r.connections.capacity() * std::mem::size_of::<LaneConnection>();
    }
    bytes as u64
}

fn measure_layout(
    commits: &[RawCommitNode],
    hint: &MainlineHint,
    rows: &[VisualCommitRow],
    sifting: bool,
) -> LayoutMetrics {
    let n = rows.len();
    let mut peak_w: u32 = 0;
    let mut sum_w: u64 = 0;
    let mut crossings: u64 = 0;
    let mut hspan: u64 = 0;
    let mut bends: u64 = 0;

    for (r, row) in rows.iter().enumerate() {
        let row_max = row
            .active_lanes
            .last()
            .copied()
            .unwrap_or(row.lane)
            .max(row.lane);
        let row_w = row_max + 1;
        if row_w > peak_w {
            peak_w = row_w;
        }
        sum_w += u64::from(row_w);

        for c in &row.connections {
            if c.is_dangling || c.from_lane == c.to_lane {
                continue;
            }
            let lo = c.from_lane.min(c.to_lane);
            let hi = c.from_lane.max(c.to_lane);
            hspan += u64::from(hi - lo);
            bends += 1;
            let horiz_row = if c.is_merge {
                r
            } else {
                r + c.to_row_offset as usize
            };
            if horiz_row >= n {
                continue;
            }
            let active = &rows[horiz_row].active_lanes;
            let start = active.partition_point(|&l| l <= lo);
            let end = active.partition_point(|&l| l < hi);
            crossings += (end - start) as u64;
        }
    }

    // Layout stability: fraction of overlapping commits that keep the same
    // lane when the window is shifted by `STABILITY_SHIFT` commits (e.g.
    // after new commits arrive at the top).
    let stability = if commits.len() > STABILITY_SHIFT * 4 {
        let shifted = &commits[STABILITY_SHIFT..];
        let shifted_rows = LaneSolver::new(12)
            .with_sifting(sifting)
            .solve_with_mainline(shifted, hint);
        let lane_by_id: HashMap<&str, u32> = rows.iter().map(|r| (r.id.as_str(), r.lane)).collect();
        let same = shifted_rows
            .iter()
            .filter(|r| lane_by_id.get(r.id.as_str()) == Some(&r.lane))
            .count();
        same as f64 / shifted_rows.len().max(1) as f64
    } else {
        1.0
    };

    LayoutMetrics {
        crossings,
        total_lanes: peak_w,
        peak_w,
        mean_w: sum_w as f64 / n.max(1) as f64,
        hspan,
        bends,
        stability,
        memory_bytes: estimate_memory_bytes(rows),
    }
}

fn discover_repos_root() -> PathBuf {
    if let Some(dir) = std::env::var_os("WAYLODE_BENCH_REPOS_DIR") {
        return PathBuf::from(dir);
    }
    // `CARGO_MANIFEST_DIR` is `<root>/GitPulse/src-tauri`.
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/app"))
}

fn solve_case<'a>(
    name: String,
    fixture: &'a Fixture,
    sifting: bool,
    metrics: LayoutMetrics,
) -> Case<'a> {
    Case::new(name, move || {
        let rows = LaneSolver::new(12)
            .with_sifting(sifting)
            .solve_with_mainline(&fixture.commits, &fixture.hint);
        let mem = estimate_memory_bytes(&rows);
        std::hint::black_box(&rows);
        Sample::default()
            .counter("rows", rows.len() as u64)
            .counter("crossings", metrics.crossings)
            .counter("total_lanes", u64::from(metrics.total_lanes))
            .counter("peak_w", u64::from(metrics.peak_w))
            .counter("hspan", metrics.hspan)
            .counter("bends", metrics.bends)
            .metric("mean_w", metrics.mean_w)
            .metric("layout_stability", metrics.stability)
            .metric("memory_mb", mem as f64 / (1024.0 * 1024.0))
    })
}

fn main() {
    let mut report = Report::new("lane_solver_sifting");
    let real_samples = report.opts.samples(15);
    let real_warmup = report.opts.warmup(2);
    let synth_samples = report.opts.samples(5);
    let synth_warmup = report.opts.warmup(1);
    let repos_root = discover_repos_root();

    let mut fixtures: Vec<Fixture> = Vec::new();
    let mut missing: Vec<&str> = Vec::new();
    for repo_name in ["GitPulse", "DevCouncil", "GitPulse-labs", "Manvi"] {
        let path = repos_root.join(repo_name);
        match load_repo_fixture(repo_name, &path, REAL_WINDOW_LIMIT) {
            Some(f) => fixtures.push(f),
            None => missing.push(repo_name),
        }
    }
    fixtures.push(synth_100k_fixture());

    if !missing.is_empty() {
        report.note(format!(
            "sibling repositories not found under {}: {:?} (set WAYLODE_BENCH_REPOS_DIR to include them)",
            repos_root.display(),
            missing
        ));
    }

    // Pre-compute deterministic layout metrics once per fixture & mode.
    let mut precomputed: Vec<(LayoutMetrics, LayoutMetrics)> = Vec::with_capacity(fixtures.len());
    for f in &fixtures {
        let base_rows = LaneSolver::new(12)
            .with_sifting(false)
            .solve_with_mainline(&f.commits, &f.hint);
        let sift_rows = LaneSolver::new(12)
            .with_sifting(true)
            .solve_with_mainline(&f.commits, &f.hint);
        let base_m = measure_layout(&f.commits, &f.hint, &base_rows, false);
        let sift_m = measure_layout(&f.commits, &f.hint, &sift_rows, true);
        precomputed.push((base_m, sift_m));
    }

    // Interleave timing samples: 5k real windows get more samples than 100k synth.
    let real_count = fixtures.len() - 1;
    let mut real_cases = Vec::new();
    for (idx, f) in fixtures[..real_count].iter().enumerate() {
        let (base_m, sift_m) = precomputed[idx];
        real_cases.push(solve_case(format!("{} baseline", f.name), f, false, base_m));
        real_cases.push(solve_case(format!("{} sifted", f.name), f, true, sift_m));
    }
    let real_rows = if real_cases.is_empty() {
        Vec::new()
    } else {
        interleave(real_cases, real_samples, real_warmup)
    };

    let synth_idx = fixtures.len() - 1;
    let synth_f = &fixtures[synth_idx];
    let (synth_base_m, synth_sift_m) = precomputed[synth_idx];
    let synth_cases = vec![
        solve_case(
            format!("{} baseline", synth_f.name),
            synth_f,
            false,
            synth_base_m,
        ),
        solve_case(
            format!("{} sifted", synth_f.name),
            synth_f,
            true,
            synth_sift_m,
        ),
    ];
    let synth_rows = interleave(synth_cases, synth_samples, synth_warmup);

    // Print a concise baseline-vs-sifted comparison summary table.
    eprintln!("\n=== LaneSolver Pass 2 (Baseline) vs. Pass 2b (Sugiyama Column Sifting) ===");
    eprintln!(
        "{:<14} {:>7} | {:>19} | {:>10} | {:>18} | {:>9} | {:>7} | {:>9} | {:>17} | {:>7}",
        "Fixture",
        "Commits",
        "Crossings (delta)",
        "peak_w",
        "mean_w (delta)",
        "hspan",
        "bends",
        "stability",
        "min_ms (ratio)",
        "mem_MB"
    );
    eprintln!("{}", "-".repeat(134));

    let all_rows: Vec<_> = real_rows.iter().chain(synth_rows.iter()).collect();
    for (idx, f) in fixtures.iter().enumerate() {
        let (base_m, sift_m) = precomputed[idx];
        let base_row = all_rows[idx * 2];
        let sift_row = all_rows[idx * 2 + 1];
        let base_ms = base_row.min().as_secs_f64() * 1000.0;
        let sift_ms = sift_row.min().as_secs_f64() * 1000.0;
        let cross_pct = if base_m.crossings > 0 {
            (sift_m.crossings as f64 - base_m.crossings as f64) / base_m.crossings as f64 * 100.0
        } else {
            0.0
        };
        let mean_w_pct = if base_m.mean_w > 0.0 {
            (sift_m.mean_w - base_m.mean_w) / base_m.mean_w * 100.0
        } else {
            0.0
        };
        let hspan_pct = if base_m.hspan > 0 {
            (sift_m.hspan as f64 - base_m.hspan as f64) / base_m.hspan as f64 * 100.0
        } else {
            0.0
        };
        let ratio = if base_ms > 0.0 {
            sift_ms / base_ms
        } else {
            1.0
        };
        eprintln!(
            "{:<14} {:>7} | {:>6}->{:<6}({:+5.1}%) | {:>4}->{:<4} | {:>6.2}->{:<6.2}({:+4.1}%) | {:>+7.1}% | {:>7} | {:.2}->{:.2} | {:>5.2}->{:<5.2}({:.2}x) | {:>6.2}",
            f.name,
            f.commits.len(),
            base_m.crossings,
            sift_m.crossings,
            cross_pct,
            base_m.peak_w,
            sift_m.peak_w,
            base_m.mean_w,
            sift_m.mean_w,
            mean_w_pct,
            hspan_pct,
            sift_m.bends,
            base_m.stability,
            sift_m.stability,
            base_ms,
            sift_ms,
            ratio,
            sift_m.memory_bytes as f64 / (1024.0 * 1024.0),
        );
    }

    report.extend(real_rows);
    report.extend(synth_rows);
    report.finish();
}
