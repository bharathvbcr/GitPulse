//! Multi-repository and 100k synthetic worktree benchmark for `LaneSolver`.
//!
//! Run with:
//!   cargo bench --manifest-path src-tauri/Cargo.toml --no-default-features --bench lane_solver
//!
//! Optional flags:
//!   --short-close <N>        Override SHORT_CLOSE_ROWS (default: lane_solver::SHORT_CLOSE_ROWS)
//!   --compare-baseline       Also print baseline (unbounded close reservation) alongside current
//!   --dump-json <name> <n> <path>
//!                            Dump solved VisualCommitRow JSON for a fixture (for visual diffing)

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use waylode_lib::graph::{
    LaneSolver, MainlineHint, RawCommitNode, VisualCommitRow, SHORT_CLOSE_ROWS,
};

/// Matches `DENSITY_CONFIGS.spacious` (`originX = 20`, `laneWidth = 30`) and
/// `MAX_GRAPH_CONTENT_WIDTH = 4096` in `src/lib/graph/graphLayout.ts`.
const MAX_GRAPH_CONTENT_WIDTH: u32 = 4_096;
const ORIGIN_X: u32 = 20;
const LANE_WIDTH: u32 = 30;
const MAX_UNCLIPPED_LANE: u32 = (MAX_GRAPH_CONTENT_WIDTH - ORIGIN_X) / LANE_WIDTH;

struct Fixture {
    name: String,
    commits: Vec<RawCommitNode>,
    hint: MainlineHint,
}

#[derive(Debug, Clone)]
struct Metrics {
    commits: usize,
    peak_w: u32,
    max_act: u32,
    mean_w: f64,
    clip_4k: usize,
    cross: u64,
    hspan: u64,
    bends: u64,
    stability: f64,
    ms: f64,
    mem_kb: usize,
}

#[allow(clippy::disallowed_methods)]
fn git_output(repo: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn load_repo_fixture(name: &str, repo: &Path, limit: usize) -> Option<Fixture> {
    if !repo.join(".git").exists() {
        return None;
    }
    let limit_str = limit.to_string();
    let raw = git_output(
        repo,
        &[
            "log",
            "--all",
            "--topo-order",
            "-n",
            &limit_str,
            "--format=format:%H%x01%P%x01%ct%x01%s%x01%an%x01%ae%x00",
        ],
    )?;

    let mut commits = Vec::with_capacity(limit);
    for record in raw.split('\0') {
        let trimmed = record.trim_start_matches('\n');
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split('\x01');
        let id = parts.next()?.trim().to_string();
        if id.is_empty() {
            continue;
        }
        let parents_raw = parts.next().unwrap_or("");
        let parent_ids = parents_raw
            .split_whitespace()
            .map(String::from)
            .collect::<Vec<_>>();
        let timestamp = parts
            .next()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        let summary = parts.next().unwrap_or("").to_string();
        let author_name = parts.next().unwrap_or("").to_string();
        let author_email = parts.next().unwrap_or("").to_string();
        commits.push(RawCommitNode {
            id,
            parent_ids,
            timestamp,
            author_name,
            author_email,
            summary,
        });
    }
    if commits.is_empty() {
        return None;
    }

    let mut branch_tips = Vec::new();
    for ref_name in [
        "refs/heads/main",
        "refs/remotes/origin/main",
        "refs/heads/master",
        "refs/remotes/origin/master",
    ] {
        if let Some(sha) = git_output(repo, &["rev-parse", "--verify", "--quiet", ref_name]) {
            let sha = sha.trim().to_string();
            if !sha.is_empty() && !branch_tips.contains(&sha) {
                branch_tips.push(sha);
            }
        }
    }
    let fallback_tip = git_output(repo, &["rev-parse", "--verify", "--quiet", "HEAD"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let label = format!("{name} ({}k)", (commits.len() + 500) / 1000);
    Some(Fixture {
        name: if commits.len() >= 1000 {
            label
        } else {
            format!("{name} ({})", commits.len())
        },
        commits,
        hint: MainlineHint {
            branch_tips,
            fallback_tip,
        },
    })
}

/// Deterministic 100k-commit synthetic worktree fixture (`Synth 100k (200 wt)`):
/// simulates a 100k-commit mainline with 200 worktree branches forked across
/// history: 50 concurrently active worktrees plus 150 unmerged worktrees whose
/// tips sit near the top of the log and close into distant mainline ancestors.
fn build_synth_100k_fixture() -> Fixture {
    const TOTAL: usize = 100_000;
    const UNMERGED_WT: usize = 150;
    const ACTIVE_WT: usize = 50;

    let mut commits: Vec<RawCommitNode> = Vec::with_capacity(TOTAL);
    let make = |id: String, parents: Vec<String>, ts: i64| RawCommitNode {
        id,
        parent_ids: parents,
        timestamp: ts,
        author_name: String::new(),
        author_email: String::new(),
        summary: String::new(),
    };

    // 1. Place 150 unmerged worktree tips near the top of the window (rows
    //    0..300), each 2 commits long closing into mainline rows spread across
    //    the lower 95k commits.
    let mut ts: i64 = 1_800_000_000;
    for wt in 0..UNMERGED_WT {
        let tip = format!("uwt{wt}_1");
        let base_c = format!("uwt{wt}_0");
        let main_fork_idx = 1_000 + (wt * 600).min(95_000);
        let fork_id = format!("m_{main_fork_idx}");
        commits.push(make(tip, vec![base_c.clone()], ts));
        ts -= 10;
        commits.push(make(base_c, vec![fork_id], ts));
        ts -= 10;
    }

    // 2. Mainline tip + 50 concurrently active worktrees that fork and merge
    //    cleanly along the mainline (producing max_act ~ 51).
    let main_count = TOTAL - commits.len() - ACTIVE_WT * 2;
    let main_tip = String::from("m_0");

    // Emit the top mainline merge that pulls in the 50 active worktrees, then
    // interleave their commits and close them into `m_200`.
    let mut first_parents = vec![String::from("m_1")];
    for w in 0..ACTIVE_WT {
        first_parents.push(format!("awt{w}_1"));
    }
    commits.push(make(main_tip.clone(), first_parents, ts));
    ts -= 10;

    for w in 0..ACTIVE_WT {
        commits.push(make(format!("awt{w}_1"), vec![format!("awt{w}_0")], ts));
        ts -= 10;
    }
    for w in 0..ACTIVE_WT {
        commits.push(make(format!("awt{w}_0"), vec![String::from("m_200")], ts));
        ts -= 10;
    }

    // 3. Remaining linear mainline commits m_1 .. m_{main_count-1}.
    for k in 1..main_count {
        let parents = if k + 1 < main_count {
            vec![format!("m_{}", k + 1)]
        } else {
            Vec::new()
        };
        commits.push(make(format!("m_{k}"), parents, ts));
        ts -= 10;
    }

    Fixture {
        name: "Synth 100k (200 wt)".to_string(),
        commits,
        hint: MainlineHint {
            branch_tips: vec![main_tip],
            fallback_tip: None,
        },
    }
}

fn measure_rows(
    rows: &[VisualCommitRow],
    short_close_rows: usize,
    commits: &[RawCommitNode],
    hint: &MainlineHint,
    ms: f64,
) -> Metrics {
    let n = rows.len();
    let mut peak_lane: u32 = 0;
    let mut max_act: u32 = 0;
    let mut sum_w: u64 = 0;
    let mut clip_4k: usize = 0;
    let mut cross: u64 = 0;
    let mut hspan: u64 = 0;
    let mut bends: u64 = 0;
    let mut mem_bytes: usize = std::mem::size_of_val(rows);

    // Track per-row max lane including active descending transit/direct edges.
    let mut row_max_lane = vec![0u32; n];
    for (i, row) in rows.iter().enumerate() {
        let mut rmax = row.lane;
        for &l in &row.active_lanes {
            rmax = rmax.max(l);
        }
        for c in &row.connections {
            rmax = rmax.max(c.from_lane);
            if !c.is_dangling {
                rmax = rmax.max(c.to_lane);
                if let Some(via) = c.via_lane {
                    rmax = rmax.max(via);
                }
            }
        }
        row_max_lane[i] = rmax;
        peak_lane = peak_lane.max(rmax);
        max_act = max_act.max(row.active_lanes.len() as u32);

        mem_bytes += row.id.capacity()
            + row.summary.capacity()
            + row.author_name.capacity()
            + row.author_email.capacity()
            + row
                .parent_ids
                .iter()
                .map(|p| p.capacity() + std::mem::size_of::<String>())
                .sum::<usize>()
            + row.active_lanes.capacity() * std::mem::size_of::<u32>()
            + row.active_lane_colors.capacity() * std::mem::size_of::<u32>()
            + row.connections.capacity()
                * std::mem::size_of::<waylode_lib::graph::LaneConnection>();
    }

    for (i, row) in rows.iter().enumerate() {
        let w = row_max_lane[i] + 1;
        sum_w += u64::from(w);
        if row_max_lane[i] > MAX_UNCLIPPED_LANE {
            clip_4k += 1;
        }
        for c in &row.connections {
            if c.is_dangling {
                continue;
            }
            if let Some(via) = c.via_lane {
                let leg1 = u64::from(c.from_lane.abs_diff(via));
                let leg2 = u64::from(via.abs_diff(c.to_lane));
                hspan += leg1 + leg2;
                bends += 2;
                // Count active lanes strictly between from_lane and via on row i,
                // and strictly between via and to_lane on target row.
                let (lo1, hi1) = if c.from_lane < via {
                    (c.from_lane, via)
                } else {
                    (via, c.from_lane)
                };
                for &al in &row.active_lanes {
                    if al > lo1 && al < hi1 {
                        cross += 1;
                    }
                }
                let target_idx = i + c.to_row_offset as usize;
                if target_idx < n {
                    let (lo2, hi2) = if via < c.to_lane {
                        (via, c.to_lane)
                    } else {
                        (c.to_lane, via)
                    };
                    for &al in &rows[target_idx].active_lanes {
                        if al > lo2 && al < hi2 {
                            cross += 1;
                        }
                    }
                }
            } else if c.from_lane != c.to_lane {
                hspan += u64::from(c.from_lane.abs_diff(c.to_lane));
                bends += 1;
                let (lo, hi) = if c.from_lane < c.to_lane {
                    (c.from_lane, c.to_lane)
                } else {
                    (c.to_lane, c.from_lane)
                };
                let check_row = if c.is_merge {
                    i
                } else {
                    (i + c.to_row_offset as usize).min(n - 1)
                };
                for &al in &rows[check_row].active_lanes {
                    if al > lo && al < hi {
                        cross += 1;
                    }
                }
            }
        }
    }

    // Stability: fraction of top-200 commits whose assigned column is identical
    // when solving the top half of the window vs the full window.
    let prefix_len = (n / 2).max(1).min(n);
    let check_len = prefix_len.min(200);
    let mut prefix_solver = LaneSolver::with_short_close_rows(12, short_close_rows);
    let prefix_rows = prefix_solver.solve_with_mainline(&commits[..prefix_len], hint);
    let full_lanes: HashMap<&str, u32> = rows[..check_len]
        .iter()
        .map(|r| (r.id.as_str(), r.lane))
        .collect();
    let stable = prefix_rows[..check_len]
        .iter()
        .filter(|r| full_lanes.get(r.id.as_str()) == Some(&r.lane))
        .count();
    let stability = if check_len > 0 {
        stable as f64 / check_len as f64
    } else {
        1.0
    };

    Metrics {
        commits: n,
        peak_w: peak_lane + 1,
        max_act,
        mean_w: if n > 0 { sum_w as f64 / n as f64 } else { 0.0 },
        clip_4k,
        cross,
        hspan,
        bends,
        stability,
        ms,
        mem_kb: mem_bytes / 1024,
    }
}

fn run_fixture(
    fixture: &Fixture,
    short_close_rows: usize,
    rounds: usize,
) -> (Metrics, Vec<VisualCommitRow>) {
    let mut times_ms = Vec::with_capacity(rounds);
    let mut last_rows = Vec::new();
    for _ in 0..rounds {
        let mut solver = LaneSolver::with_short_close_rows(12, short_close_rows);
        let t0 = Instant::now();
        last_rows = solver.solve_with_mainline(&fixture.commits, &fixture.hint);
        times_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    times_ms.sort_by(|a, b| a.total_cmp(b));
    let median_ms = times_ms[times_ms.len() / 2];
    let metrics = measure_rows(
        &last_rows,
        short_close_rows,
        &fixture.commits,
        &fixture.hint,
        median_ms,
    );
    (metrics, last_rows)
}

fn discover_fixtures() -> Vec<Fixture> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().unwrap_or(&manifest_dir).to_path_buf();
    let workspace_parent = repo_root.parent().unwrap_or(&repo_root).to_path_buf();

    let candidates = [
        ("GitPulse", repo_root.clone()),
        ("DevCouncil", workspace_parent.join("DevCouncil")),
        ("Portfolio-VBCR", workspace_parent.join("Portfolio-VBCR")),
        ("Manvi", workspace_parent.join("Manvi")),
        ("GitPulse-labs", workspace_parent.join("GitPulse-labs")),
    ];

    let mut fixtures = Vec::new();
    for (name, path) in candidates {
        if let Some(f) = load_repo_fixture(name, &path, 5_000) {
            fixtures.push(f);
        }
    }
    fixtures.push(build_synth_100k_fixture());
    fixtures
}

fn print_header() {
    println!(
        "{:<22} {:>7} {:>7} {:>7} {:>8} {:>8} {:>9} {:>10} {:>7} {:>6} {:>8} {:>8}",
        "fixture",
        "commits",
        "peak_w",
        "max_act",
        "mean_w",
        "clip>4k",
        "cross",
        "hspan",
        "bends",
        "stab",
        "ms",
        "mem_kb"
    );
    println!("{}", "-".repeat(120));
}

fn print_row(label: &str, m: &Metrics) {
    println!(
        "{:<22} {:>7} {:>7} {:>7} {:>8.2} {:>8} {:>9} {:>10} {:>7} {:>6.3} {:>8.2} {:>8}",
        label,
        m.commits,
        m.peak_w,
        m.max_act,
        m.mean_w,
        m.clip_4k,
        m.cross,
        m.hspan,
        m.bends,
        m.stability,
        m.ms,
        m.mem_kb
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut short_close_rows = SHORT_CLOSE_ROWS;
    let mut compare_baseline = false;
    let mut dump_spec: Option<(String, usize, PathBuf)> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--short-close" if i + 1 < args.len() => {
                short_close_rows = args[i + 1].parse().expect("valid --short-close usize");
                i += 2;
            }
            "--compare-baseline" => {
                compare_baseline = true;
                i += 1;
            }
            "--dump-json" if i + 3 < args.len() => {
                let name = args[i + 1].clone();
                let count: usize = args[i + 2].parse().expect("valid dump count");
                let out = PathBuf::from(&args[i + 3]);
                dump_spec = Some((name, count, out));
                i += 4;
            }
            _ => {
                i += 1;
            }
        }
    }

    let fixtures = discover_fixtures();

    if let Some((target_name, count, out_path)) = dump_spec {
        let fixture = fixtures
            .iter()
            .find(|f| f.name.to_lowercase().contains(&target_name.to_lowercase()))
            .expect("matching fixture for --dump-json");
        let mut solver = LaneSolver::with_short_close_rows(12, short_close_rows);
        let rows = solver.solve_with_mainline(&fixture.commits, &fixture.hint);
        let slice = &rows[..count.min(rows.len())];
        let json = serde_json::to_string(slice).expect("serialize rows");
        std::fs::write(&out_path, json).expect("write dump json");
        println!(
            "Dumped {} rows from {} (short_close_rows={}) to {}",
            slice.len(),
            fixture.name,
            short_close_rows,
            out_path.display()
        );
        return;
    }

    println!("LaneSolver benchmark (SHORT_CLOSE_ROWS = {short_close_rows})");
    print_header();
    for fixture in &fixtures {
        let rounds = if fixture.commits.len() >= 50_000 {
            3
        } else {
            5
        };
        let (m, _) = run_fixture(fixture, short_close_rows, rounds);
        print_row(&fixture.name, &m);
        if compare_baseline {
            let (base, _) = run_fixture(fixture, usize::MAX, rounds);
            print_row(&format!("  baseline ({})", fixture.name), &base);
        }
    }
}
