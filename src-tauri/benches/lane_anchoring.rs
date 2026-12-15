//! Benchmark comparing baseline stateless `LaneSolver` versus pre-reserved
//! prior-column anchoring (`LayoutAnchorHint`) across real repository histories
//! (GitPulse 5k, DevCouncil 5k when present) and a 100k-commit synthetic DAG.
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench lane_anchoring`
//!
//! Reports `peak_w`, `mean_w`, `crossings`, `hspan`, `bends`, stability churn
//! (percentage of existing commits changing column), solver latency (ms), and
//! anchor cache memory (bytes).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;
use waylode_lib::graph::{
    LaneSolver, LayoutAnchorHint, MainlineHint, RawCommitNode, VisualCommitRow,
};
use waylode_lib::procguard::LockedSpawn;

#[derive(Debug, Clone, Copy)]
struct LayoutMetrics {
    peak_w: u32,
    mean_w: f64,
    crossings: u64,
    hspan: u64,
    bends: u64,
}

fn measure_layout(rows: &[VisualCommitRow]) -> LayoutMetrics {
    if rows.is_empty() {
        return LayoutMetrics {
            peak_w: 0,
            mean_w: 0.0,
            crossings: 0,
            hspan: 0,
            bends: 0,
        };
    }

    let mut peak_w: u32 = 0;
    let mut sum_w: u64 = 0;
    let mut crossings: u64 = 0;
    let mut hspan: u64 = 0;
    let mut bends: u64 = 0;

    for (i, row) in rows.iter().enumerate() {
        let row_max = row
            .active_lanes
            .iter()
            .copied()
            .chain(std::iter::once(row.lane))
            .max()
            .unwrap_or(0);
        let width_here = row_max + 1;
        peak_w = peak_w.max(width_here);
        sum_w += u64::from(row.active_lanes.len() as u32);

        for conn in &row.connections {
            if conn.is_dangling {
                continue;
            }
            let span = conn.from_lane.abs_diff(conn.to_lane);
            hspan += u64::from(span);
            if span > 0 {
                bends += 1;
                let lo = conn.from_lane.min(conn.to_lane);
                let hi = conn.from_lane.max(conn.to_lane);
                let bend_row = if conn.is_merge {
                    i
                } else {
                    (i + conn.to_row_offset as usize).min(rows.len() - 1)
                };
                for &lane in &rows[bend_row].active_lanes {
                    if lane > lo && lane < hi {
                        crossings += 1;
                    }
                }
            }
        }
    }

    LayoutMetrics {
        peak_w,
        mean_w: sum_w as f64 / rows.len() as f64,
        crossings,
        hspan,
        bends,
    }
}

fn compute_churn_pct(before: &[VisualCommitRow], after: &[VisualCommitRow]) -> (usize, usize, f64) {
    let mut prior_lane: HashMap<&str, u32> = HashMap::with_capacity(before.len());
    for row in before {
        prior_lane.entry(row.id.as_str()).or_insert(row.lane);
    }
    let mut common = 0usize;
    let mut changed = 0usize;
    for row in after {
        if let Some(&old_lane) = prior_lane.get(row.id.as_str()) {
            common += 1;
            if old_lane != row.lane {
                changed += 1;
            }
        }
    }
    let pct = if common == 0 {
        0.0
    } else {
        (changed as f64 / common as f64) * 100.0
    };
    (changed, common, pct)
}

fn load_git_history(repo: &Path, limit: usize) -> Option<(Vec<RawCommitNode>, MainlineHint)> {
    if !repo.join(".git").exists() {
        return None;
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "log",
            "--topo-order",
            "--all",
            &format!("-n{limit}"),
            "--format=format:%H%x01%P%x01%ct%x01%s%x01%an%x01%ae%x00",
        ])
        .output_locked()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut commits = Vec::with_capacity(limit);
    for rec in text.split('\0') {
        if rec.is_empty() {
            continue;
        }
        let mut parts = rec.split('\x01');
        let id = parts.next().unwrap_or("").trim().to_string();
        if id.is_empty() {
            continue;
        }
        let parents_str = parts.next().unwrap_or("");
        let parent_ids: Vec<String> = parents_str.split_whitespace().map(String::from).collect();
        let timestamp = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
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

    let head = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "HEAD"])
        .output_locked()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());

    let main_tip = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--verify", "refs/heads/main"])
        .output_locked()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());

    let hint = MainlineHint {
        branch_tips: main_tip.into_iter().collect(),
        fallback_tip: head,
    };
    Some((commits, hint))
}

fn synthetic_merge_heavy(n: usize) -> (Vec<RawCommitNode>, MainlineHint) {
    let cycles = n / 6;
    let mut commits = Vec::with_capacity(cycles * 6 + 1);
    for i in (0..cycles).rev() {
        let mainline = if i == 0 {
            "root".to_string()
        } else {
            format!("m{}", i - 1)
        };
        let mk = |id: String, parent_ids: Vec<String>| RawCommitNode {
            summary: format!("commit {id}"),
            id,
            parent_ids,
            timestamp: i as i64,
            author_name: "Bench".to_string(),
            author_email: "bench@example.com".to_string(),
        };
        commits.push(mk(format!("t{i}"), vec![format!("d{i}")]));
        commits.push(mk(format!("e{i}"), vec![format!("m{i}")]));
        commits.push(mk(format!("d{i}"), vec![format!("dp{i}")]));
        commits.push(mk(format!("dp{i}"), vec![]));
        commits.push(mk(format!("m{i}"), vec![mainline, format!("f{i}")]));
        commits.push(mk(format!("f{i}"), vec![]));
    }
    commits.push(RawCommitNode {
        id: "root".to_string(),
        parent_ids: Vec::new(),
        timestamp: 0,
        author_name: "Bench".to_string(),
        author_email: "bench@example.com".to_string(),
        summary: "root".to_string(),
    });
    let hint = MainlineHint {
        branch_tips: vec![format!("m{}", cycles.saturating_sub(1))],
        fallback_tip: None,
    };
    (commits, hint)
}

fn prepend_fork_commit(commits: &[RawCommitNode], fork_idx: usize) -> Vec<RawCommitNode> {
    let idx = fork_idx.min(commits.len().saturating_sub(1));
    let mut out = Vec::with_capacity(commits.len() + 1);
    out.push(RawCommitNode {
        id: format!("bench_fork_at_{idx}"),
        parent_ids: vec![commits[idx].id.clone()],
        timestamp: commits[0].timestamp + 1,
        author_name: "Bench".to_string(),
        author_email: "bench@example.com".to_string(),
        summary: format!("New branch commit forked at row {idx}"),
    });
    out.extend_from_slice(commits);
    out
}

fn prepend_tip_extension(
    commits: &[RawCommitNode],
    before_rows: &[VisualCommitRow],
) -> Option<Vec<RawCommitNode>> {
    // Pick the first non-mainline commit in the top half of the window.
    let target = before_rows.iter().find(|r| !r.is_mainline)?;
    let mut out = Vec::with_capacity(commits.len() + 1);
    out.push(RawCommitNode {
        id: format!("bench_extend_{}", &target.id[..target.id.len().min(8)]),
        parent_ids: vec![target.id.clone()],
        timestamp: commits[0].timestamp + 1,
        author_name: "Bench".to_string(),
        author_email: "bench@example.com".to_string(),
        summary: "Extended branch tip".to_string(),
    });
    out.extend_from_slice(commits);
    Some(out)
}

fn time_solve<F>(iters: usize, mut f: F) -> (Vec<VisualCommitRow>, f64)
where
    F: FnMut() -> Vec<VisualCommitRow>,
{
    let mut last = f(); // warmup
    let start = Instant::now();
    for _ in 0..iters {
        last = f();
        std::hint::black_box(&last);
    }
    let avg_ms = start.elapsed().as_secs_f64() * 1000.0 / iters as f64;
    (last, avg_ms)
}

fn run_fixture(
    name: &str,
    commits: &[RawCommitNode],
    hint: &MainlineHint,
    fork_offsets: &[usize],
    iters: usize,
) {
    println!("\n=== Fixture: {name} ({} commits) ===", commits.len());
    println!(
        "{:<20} {:<10} {:>6} {:>7} {:>10} {:>10} {:>8} {:>9} {:>9} {:>12}",
        "Scenario",
        "Mode",
        "peak_w",
        "mean_w",
        "crossings",
        "hspan",
        "bends",
        "churn%",
        "solve_ms",
        "cache_bytes"
    );

    let (cold_base, cold_base_ms) = time_solve(iters, || {
        LaneSolver::new(12).solve_with_mainline(commits, hint)
    });
    let (cold_empty, cold_empty_ms) = time_solve(iters, || {
        LaneSolver::new(12).solve_with_anchors(commits, hint, &LayoutAnchorHint::default())
    });
    assert_eq!(
        cold_base, cold_empty,
        "empty LayoutAnchorHint must be bit-for-bit identical to baseline"
    );
    let anchors = LayoutAnchorHint::from_rows(&cold_base);
    let cache_bytes = anchors.estimated_bytes();

    let m_cold = measure_layout(&cold_base);
    println!(
        "{:<20} {:<10} {:>6} {:>7.2} {:>10} {:>10} {:>8} {:>8.2}% {:>9.3} {:>12}",
        "cold-start",
        "baseline",
        m_cold.peak_w,
        m_cold.mean_w,
        m_cold.crossings,
        m_cold.hspan,
        m_cold.bends,
        0.0,
        cold_base_ms,
        0
    );
    println!(
        "{:<20} {:<10} {:>6} {:>7.2} {:>10} {:>10} {:>8} {:>8.2}% {:>9.3} {:>12}",
        "cold-start",
        "empty-hint",
        m_cold.peak_w,
        m_cold.mean_w,
        m_cold.crossings,
        m_cold.hspan,
        m_cold.bends,
        0.0,
        cold_empty_ms,
        cache_bytes
    );

    for &offset in fork_offsets {
        if offset >= commits.len() {
            continue;
        }
        let scenario = format!("fork@{offset}");
        let mutated = prepend_fork_commit(commits, offset);

        let (base_after, base_ms) = time_solve(iters, || {
            LaneSolver::new(12).solve_with_mainline(&mutated, hint)
        });
        let (anch_after, anch_ms) = time_solve(iters, || {
            LaneSolver::new(12).solve_with_anchors(&mutated, hint, &anchors)
        });

        let mb = measure_layout(&base_after);
        let ma = measure_layout(&anch_after);
        let (_, _, base_churn) = compute_churn_pct(&cold_base, &base_after);
        let (_, _, anch_churn) = compute_churn_pct(&cold_base, &anch_after);

        println!(
            "{:<20} {:<10} {:>6} {:>7.2} {:>10} {:>10} {:>8} {:>8.2}% {:>9.3} {:>12}",
            scenario,
            "baseline",
            mb.peak_w,
            mb.mean_w,
            mb.crossings,
            mb.hspan,
            mb.bends,
            base_churn,
            base_ms,
            0
        );
        println!(
            "{:<20} {:<10} {:>6} {:>7.2} {:>10} {:>10} {:>8} {:>8.2}% {:>9.3} {:>12}",
            scenario,
            "anchored",
            ma.peak_w,
            ma.mean_w,
            ma.crossings,
            ma.hspan,
            ma.bends,
            anch_churn,
            anch_ms,
            cache_bytes
        );
    }

    if let Some(extended) = prepend_tip_extension(commits, &cold_base) {
        let (base_after, base_ms) = time_solve(iters, || {
            LaneSolver::new(12).solve_with_mainline(&extended, hint)
        });
        let (anch_after, anch_ms) = time_solve(iters, || {
            LaneSolver::new(12).solve_with_anchors(&extended, hint, &anchors)
        });
        let mb = measure_layout(&base_after);
        let ma = measure_layout(&anch_after);
        let (_, _, base_churn) = compute_churn_pct(&cold_base, &base_after);
        let (_, _, anch_churn) = compute_churn_pct(&cold_base, &anch_after);
        println!(
            "{:<20} {:<10} {:>6} {:>7.2} {:>10} {:>10} {:>8} {:>8.2}% {:>9.3} {:>12}",
            "tip-extend",
            "baseline",
            mb.peak_w,
            mb.mean_w,
            mb.crossings,
            mb.hspan,
            mb.bends,
            base_churn,
            base_ms,
            0
        );
        println!(
            "{:<20} {:<10} {:>6} {:>7.2} {:>10} {:>10} {:>8} {:>8.2}% {:>9.3} {:>12}",
            "tip-extend",
            "anchored",
            ma.peak_w,
            ma.mean_w,
            ma.crossings,
            ma.hspan,
            ma.bends,
            anch_churn,
            anch_ms,
            cache_bytes
        );
    }
    println!(
        "  anchors stored: {} entries ({:.1} KiB)",
        anchors.len(),
        cache_bytes as f64 / 1024.0
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let smoke = args.iter().any(|a| a == "--smoke");
    let dump_sample = args
        .windows(2)
        .find(|w| w[0] == "--dump-sample")
        .map(|w| PathBuf::from(&w[1]));
    let iters_5k = if smoke { 3 } else { 15 };
    let iters_100k = if smoke { 1 } else { 3 };

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let gitpulse_repo = std::env::var("GITPULSE_REPO")
        .map(PathBuf::from)
        .unwrap_or_else(|_| manifest_dir.parent().unwrap_or(&manifest_dir).to_path_buf());
    if let Some((commits, hint)) = load_git_history(&gitpulse_repo, 5_000) {
        run_fixture("GitPulse 5k", &commits, &hint, &[500, 2500], iters_5k);
    }

    let devcouncil_repo = std::env::var("DEVCOUNCIL_REPO")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            gitpulse_repo
                .parent()
                .map(|p| p.join("DevCouncil"))
                .unwrap_or_else(|| PathBuf::from("/app/DevCouncil"))
        });
    if let Some((commits, hint)) = load_git_history(&devcouncil_repo, 5_000) {
        if let Some(ref out_path) = dump_sample {
            let before = LaneSolver::new(12).solve_with_mainline(&commits, &hint);
            let anchors = LayoutAnchorHint::from_rows(&before);
            let mutated = prepend_fork_commit(&commits, 500);
            let after_base = LaneSolver::new(12).solve_with_mainline(&mutated, &hint);
            let after_anch = LaneSolver::new(12).solve_with_anchors(&mutated, &hint, &anchors);
            let (base_changed, common, base_pct) = compute_churn_pct(&before, &after_base);
            let (anch_changed, _, anch_pct) = compute_churn_pct(&before, &after_anch);
            let payload = serde_json::json!({
                "repo": "DevCouncil 5k",
                "scenario": "fork@500",
                "common": common,
                "baseline_changed": base_changed,
                "baseline_churn_pct": base_pct,
                "anchored_changed": anch_changed,
                "anchored_churn_pct": anch_pct,
                "before": &before[..before.len().min(32)],
                "after_baseline": &after_base[..after_base.len().min(33)],
                "after_anchored": &after_anch[..after_anch.len().min(33)],
            });
            std::fs::write(out_path, serde_json::to_string_pretty(&payload).unwrap())
                .expect("write sample json");
        }
        run_fixture("DevCouncil 5k", &commits, &hint, &[500, 2500], iters_5k);
    }

    let (syn_commits, syn_hint) = synthetic_merge_heavy(100_000);
    run_fixture(
        "Synthetic 100k",
        &syn_commits,
        &syn_hint,
        &[500, 2500, 50_000],
        iters_100k,
    );
}
