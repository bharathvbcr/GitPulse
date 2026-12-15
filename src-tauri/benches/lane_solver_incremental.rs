//! Benchmark for `LaneSolver::solve_incremental` vs cold `solve_with_state`.
//!
//! Reports layout quality (`crossings`, `peak_w`, `mean_w`, `hspan`, `bends`),
//! stability churn (`churn_pct`), cold-solve time, incremental-update time,
//! speedup over cold solve, and `SolvedGraphState::estimated_bytes` across
//! real local repositories (when present) and the 100k-commit 200-worktree
//! synthetic fixture.
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench lane_solver_incremental`
//! (`-- --smoke` for 3 samples, `-- --json <path>` for JSON report).

mod common;

use common::{interleave, Case, Report, Sample};
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use waylode_lib::graph::{LaneSolver, MainlineHint, RawCommitNode, VisualCommitRow};
use waylode_lib::procguard::LockedSpawn;

struct LayoutMetrics {
    crossings: u64,
    peak_w: u64,
    mean_w: f64,
    hspan: u64,
    bends: u64,
}

fn measure_layout(rows: &[VisualCommitRow]) -> LayoutMetrics {
    if rows.is_empty() {
        return LayoutMetrics {
            crossings: 0,
            peak_w: 0,
            mean_w: 0.0,
            hspan: 0,
            bends: 0,
        };
    }
    let mut peak_w: u64 = 0;
    let mut active_sum: u64 = 0;
    let mut hspan: u64 = 0;
    let mut bends: u64 = 0;
    let mut crossings: u64 = 0;

    for row in rows {
        let row_max = row
            .active_lanes
            .iter()
            .copied()
            .chain(std::iter::once(row.lane))
            .max()
            .unwrap_or(0) as u64
            + 1;
        peak_w = peak_w.max(row_max);
        active_sum += row.active_lanes.len() as u64;

        for conn in &row.connections {
            if conn.is_dangling {
                continue;
            }
            let span = conn.from_lane.abs_diff(conn.to_lane) as u64;
            hspan += span;
            if span > 0 {
                bends += 1;
                let lo = conn.from_lane.min(conn.to_lane);
                let hi = conn.from_lane.max(conn.to_lane);
                // Count active vertical lanes strictly between `lo` and `hi`
                // that this horizontal bend crosses on this row.
                let crossed = row
                    .active_lanes
                    .iter()
                    .filter(|&&l| l > lo && l < hi)
                    .count() as u64;
                crossings += crossed;
            }
        }
    }

    LayoutMetrics {
        crossings,
        peak_w,
        mean_w: active_sum as f64 / rows.len() as f64,
        hspan,
        bends,
    }
}

fn measure_churn_pct(
    before: &[VisualCommitRow],
    after: &[VisualCommitRow],
    prepended: usize,
) -> f64 {
    let overlap = after.len().saturating_sub(prepended).min(before.len());
    if overlap == 0 {
        return 0.0;
    }
    let moved = (0..overlap)
        .filter(|&j| before[j].lane != after[prepended + j].lane)
        .count();
    (moved as f64 * 100.0) / overlap as f64
}

fn synth_200_worktree_history(count: usize, worktrees: usize) -> Vec<RawCommitNode> {
    let mut commits = Vec::with_capacity(count);
    let mut tips: Vec<Option<String>> = vec![None; worktrees];
    let mut state: u64 = 0x5EED_C0DE_1234_5678;
    let mut next_rand = || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        state
    };

    // Build oldest-first, then reverse to newest-first topological order.
    for i in 0..count {
        let id = format!("{i:040x}");
        let branch = if i == 0 || (next_rand() % 100) < 18 {
            0
        } else {
            1 + ((next_rand() as usize) % (worktrees.saturating_sub(1).max(1)))
        };

        let mut parents = Vec::new();
        if let Some(prev) = tips[branch].clone() {
            parents.push(prev);
        } else if let Some(main_tip) = tips[0].clone() {
            parents.push(main_tip);
        }

        // Periodic merges back into mainline from active worktrees.
        if branch == 0 && i > 0 && (next_rand() % 100) < 25 {
            let other = 1 + ((next_rand() as usize) % (worktrees.saturating_sub(1).max(1)));
            if let Some(other_tip) = tips[other].clone() {
                if !parents.contains(&other_tip) {
                    parents.push(other_tip);
                }
            }
        }

        tips[branch] = Some(id.clone());
        commits.push(RawCommitNode {
            id,
            parent_ids: parents,
            timestamp: 1_700_000_000 + i as i64,
            author_name: "Synth Agent".to_string(),
            author_email: "agent@example.com".to_string(),
            summary: format!("feat(wt-{branch}): incremental commit {i}"),
        });
    }
    commits.reverse();
    commits
}

fn load_git_repo_history(repo_path: &Path, limit: usize) -> Option<Vec<RawCommitNode>> {
    if !repo_path.join(".git").exists() {
        return None;
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .args([
            "log",
            "--topo-order",
            "--all",
            &format!("-n{limit}"),
            "--format=%H%x1f%P%x1f%ct%x1f%an%x1f%ae%x1f%s",
        ])
        .output_locked()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let mut commits = Vec::new();
    for line in text.lines() {
        let mut parts = line.split('\x1f');
        let id = parts.next()?.to_string();
        let parents_str = parts.next()?;
        let timestamp = parts.next()?.parse::<i64>().unwrap_or(0);
        let author_name = parts.next().unwrap_or("").to_string();
        let author_email = parts.next().unwrap_or("").to_string();
        let summary = parts.next().unwrap_or("").to_string();
        let parent_ids = if parents_str.trim().is_empty() {
            Vec::new()
        } else {
            parents_str.split_whitespace().map(String::from).collect()
        };
        commits.push(RawCommitNode {
            id,
            parent_ids,
            timestamp,
            author_name,
            author_email,
            summary,
        });
    }
    if commits.len() < 20 {
        return None;
    }
    Some(commits)
}

fn make_prepended_window(
    base: &[RawCommitNode],
    k: usize,
    keep_window_size: bool,
) -> Vec<RawCommitNode> {
    let mut prefix = Vec::with_capacity(k);
    // Attach the prepended branch chain to an older commit inside the window
    // (not the mainline tip at index 0) so stateless re-solves experience real
    // branch-prepend lane churn while `solve_incremental` holds 0.00% churn.
    let anchor_idx = if base.len() > 24 {
        24
    } else {
        base.len().saturating_sub(1)
    };
    for i in (0..k).rev() {
        let parent = if i + 1 < k {
            format!("prepended_{:036x}", i + 1)
        } else {
            base[anchor_idx].id.clone()
        };
        prefix.push(RawCommitNode {
            id: format!("prepended_{i:036x}"),
            parent_ids: vec![parent],
            timestamp: base[0].timestamp + (k - i) as i64,
            author_name: "Agent".to_string(),
            author_email: "agent@example.com".to_string(),
            summary: format!("feat(prefix): prepended commit {i}"),
        });
    }
    prefix.reverse();
    let mut next = prefix;
    next.extend_from_slice(base);
    if keep_window_size {
        next.truncate(base.len());
    }
    next
}

fn main() {
    let mut report = Report::new("lane_solver_incremental");
    let opts = &report.opts;

    let mut fixtures: Vec<(String, Vec<RawCommitNode>, usize)> = Vec::new();

    // Real repository fixtures when present in the workspace.
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo_root) = manifest_dir.parent() {
        if let Some(commits) = load_git_repo_history(repo_root, 5_000) {
            fixtures.push((format!("GitPulse {}k", commits.len() / 1000), commits, 1));
        }
    }
    for (name, path, limit) in [
        ("DevCouncil 5k", "/app/DevCouncil", 5_000usize),
        ("GitPulse-labs 5k", "/app/GitPulse-labs", 5_000usize),
        ("Manvi 2.8k", "/app/Manvi", 2_800usize),
    ] {
        if let Some(commits) = load_git_repo_history(Path::new(path), limit) {
            fixtures.push((name.to_string(), commits, 1));
        }
    }

    // 100k synthetic 200-worktree fixture (10-commit prepend target < 1ms).
    fixtures.push((
        "Synth 100k (200wt)".to_string(),
        synth_200_worktree_history(100_000, 200),
        10,
    ));

    let mut summary_lines: Vec<String> = Vec::new();
    let mut cached_states = Vec::new();
    let mut next_windows = Vec::new();
    let mut hints = Vec::new();
    let mut cases: Vec<Case> = Vec::new();

    for (label, commits, k) in &fixtures {
        let hint = MainlineHint {
            branch_tips: vec![commits[0].id.clone()],
            fallback_tip: Some(commits[0].id.clone()),
        };
        let mut solver = LaneSolver::new(12);
        let cold_state = solver.solve_with_state(commits, &hint);
        let cold_rows = cold_state.to_visual_rows();

        let next_window = make_prepended_window(commits, *k, true);
        let full_re_rows = solver.solve_with_mainline(&next_window, &hint);
        let incr_state = solver.solve_incremental(&cold_state, &next_window, &hint);
        let incr_rows = incr_state.to_visual_rows();

        let baseline_churn = measure_churn_pct(&cold_rows, &full_re_rows, *k);
        let incr_churn = measure_churn_pct(&cold_rows, &incr_rows, *k);
        let metrics = measure_layout(&incr_rows);
        let cache_bytes = incr_state.estimated_bytes();

        if cached_states.is_empty() {
            if let Ok(dump_path) = std::env::var("LANE_SOLVER_DUMP_VISUAL") {
                let slice_n = 48.min(cold_rows.len());
                let payload = serde_json::json!({
                    "label": label,
                    "total_commits": commits.len(),
                    "k": k,
                    "stateless_churn_pct": baseline_churn,
                    "incremental_churn_pct": incr_churn,
                    "before": &cold_rows[..slice_n],
                    "stateless_after": &full_re_rows[..slice_n.min(full_re_rows.len())],
                    "incremental_after": &incr_rows[..slice_n.min(incr_rows.len())],
                });
                if let Ok(json) = serde_json::to_string_pretty(&payload) {
                    let _ = std::fs::write(&dump_path, json);
                }
            }
        }

        // Map of commit -> lane sanity check.
        let _idx: HashMap<&str, u32> = incr_rows.iter().map(|r| (r.id.as_str(), r.lane)).collect();

        summary_lines.push(format!(
            "{label}: n={} k={k} crossings={} peak_w={} mean_w={:.2} hspan={} bends={} \
             stateless_churn={:.2}% incr_churn={:.2}% cache_mb={:.2} incremental={}",
            commits.len(),
            metrics.crossings,
            metrics.peak_w,
            metrics.mean_w,
            metrics.hspan,
            metrics.bends,
            baseline_churn,
            incr_churn,
            cache_bytes as f64 / (1024.0 * 1024.0),
            incr_state.was_incremental(),
        ));

        cached_states.push(cold_state);
        next_windows.push(next_window);
        hints.push(hint);
    }

    for (i, (label, commits, k)) in fixtures.iter().enumerate() {
        let hint = &hints[i];
        let prev = &cached_states[i];
        let next_window = &next_windows[i];
        let k_val = *k;

        let cold_rows = prev.to_visual_rows();
        let incr_check = LaneSolver::new(12).solve_incremental(prev, next_window, hint);
        let incr_rows = incr_check.to_visual_rows();
        let metrics = measure_layout(&incr_rows);
        let incr_churn = measure_churn_pct(&cold_rows, &incr_rows, k_val);
        let cache_bytes = incr_check.estimated_bytes() as u64;

        cases.push(Case::new(format!("cold {label}"), move || {
            let mut solver = LaneSolver::new(12);
            let state = solver.solve_with_state(commits, hint);
            std::hint::black_box(&state);
            Sample::default()
                .counter("rows", state.len() as u64)
                .counter("cache_bytes", state.estimated_bytes() as u64)
        }));

        cases.push(Case::new(
            format!("incremental +{k_val} {label}"),
            move || {
                let mut solver = LaneSolver::new(12);
                let state = solver.solve_incremental(prev, next_window, hint);
                debug_assert!(state.was_incremental());
                std::hint::black_box(&state);
                Sample::default()
                    .counter("rows", state.len() as u64)
                    .counter("crossings", metrics.crossings)
                    .counter("peak_w", metrics.peak_w)
                    .counter("hspan", metrics.hspan)
                    .counter("bends", metrics.bends)
                    .counter("cache_bytes", cache_bytes)
                    .metric("mean_w", metrics.mean_w)
                    .metric("churn_pct", incr_churn)
            },
        ));
    }

    let rows = interleave(cases, opts.samples(7), opts.warmup(1));
    for line in &summary_lines {
        eprintln!("[lane_solver_incremental] {line}");
        report.note(line.clone());
    }
    report.extend(rows);
    report.finish();
}
