//! Benchmark for the incremental lane solver and compact `lane_spans` payload.
//!
//! Measures:
//! - First 5k window solve time
//! - Incremental 10k page solve times up to 100k commits (vs single-shot)
//! - Serialized payload bytes and `lane_spans` count
//! - Peak RSS (VmHWM on Linux)
//! - Graph layout quality metrics: crossings, peak/mean width, horizontal span,
//!   bends, and cross-page layout-stability score
//!
//! Fixtures:
//! - `GitPulse` (5k real commits from `GITPULSE_BENCH_GITPULSE` or repo root)
//! - `DevCouncil` (5k real commits from `GITPULSE_BENCH_DEVCOUNCIL` or `/app/DevCouncil`)
//! - `Synth 100k (200 wt)` (deterministic 100,000-commit 200-worktree DAG)
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench incremental_lane_solver`

use std::path::{Path, PathBuf};
use std::time::Instant;
use waylode_lib::engine::GitReader;
use waylode_lib::graph::{
    IncrementalLaneSolver, LaneSpan, MainlineHint, RawCommitNode, RefScope, SolvedPage,
    VisualCommitRow,
};

struct QualityMetrics {
    peak_width: u32,
    mean_width: f64,
    crossings: u64,
    total_hspan: u64,
    bends: u64,
    live_edges: u64,
    span_count: usize,
    active_lane_entries_equivalent: u64,
    layout_stability: f64,
}

fn synthetic_worktree_history(total_commits: usize, worktrees: usize) -> Vec<RawCommitNode> {
    let mut commits = Vec::with_capacity(total_commits);
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next_u64 = || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        state
    };

    // Track the most recent commit index (in chronological order, 0 = root) for
    // mainline (slot 0) and `worktrees` side branches (slots 1..=worktrees).
    let mut heads: Vec<Option<usize>> = vec![None; worktrees + 1];
    let mut raw_chrono: Vec<(String, Vec<String>, i64)> = Vec::with_capacity(total_commits);

    for chrono_idx in 0..total_commits {
        let id = format!("{chrono_idx:040x}");
        let ts = 1_700_000_000 + chrono_idx as i64;
        if chrono_idx == 0 {
            heads[0] = Some(0);
            raw_chrono.push((id, Vec::new(), ts));
            continue;
        }
        let roll = next_u64() % 100;
        if roll < 22 {
            // Mainline commit (occasionally merging a worktree branch).
            let mut parents = Vec::with_capacity(2);
            if let Some(m) = heads[0] {
                parents.push(format!("{m:040x}"));
            }
            if roll < 8 {
                let wt = 1 + (next_u64() as usize % worktrees);
                if let Some(wt_head) = heads[wt] {
                    let wt_id = format!("{wt_head:040x}");
                    if !parents.contains(&wt_id) {
                        parents.push(wt_id);
                    }
                    // Branch recycled after merge: next commit on this worktree forks from mainline.
                    heads[wt] = None;
                }
            }
            heads[0] = Some(chrono_idx);
            raw_chrono.push((id, parents, ts));
        } else {
            // Worktree commit: continues its worktree or forks from mainline.
            let wt = 1 + (next_u64() as usize % worktrees);
            let parent = heads[wt].or(heads[0]);
            let parents = parent
                .map(|p| vec![format!("{p:040x}")])
                .unwrap_or_default();
            heads[wt] = Some(chrono_idx);
            raw_chrono.push((id, parents, ts));
        }
    }

    // Reverse into newest-first topological order.
    for (id, parent_ids, timestamp) in raw_chrono.into_iter().rev() {
        commits.push(RawCommitNode {
            id,
            parent_ids,
            timestamp,
            author_name: "Bench Author".to_string(),
            author_email: "bench@example.com".to_string(),
            summary: "feat(graph): synthetic worktree commit".to_string(),
        });
    }
    commits
}

fn merge_spans(existing: &mut Vec<LaneSpan>, incoming: &[LaneSpan]) {
    existing.extend_from_slice(incoming);
    existing.sort_unstable_by_key(|s| (s.lane, s.start_row, s.end_row));
    let mut merged: Vec<LaneSpan> = Vec::with_capacity(existing.len());
    for span in existing.drain(..) {
        if let Some(last) = merged.last_mut() {
            if last.lane == span.lane
                && last.color_index == span.color_index
                && span.start_row <= last.end_row.saturating_add(1)
            {
                last.end_row = last.end_row.max(span.end_row);
                continue;
            }
        }
        merged.push(span);
    }
    *existing = merged;
}

fn compute_quality_metrics(
    rows: &[VisualCommitRow],
    spans: &[LaneSpan],
    max_lane: u32,
    layout_stability: f64,
) -> QualityMetrics {
    let n = rows.len();
    let mut active_lane_entries_equivalent: u64 = 0;
    for span in spans {
        active_lane_entries_equivalent += (span.end_row - span.start_row + 1) as u64;
    }
    let mean_width = if n > 0 {
        active_lane_entries_equivalent as f64 / n as f64
    } else {
        0.0
    };

    // Build per-row active lane list only for crossing estimation on bounded sample
    // or full set when n <= 10_000; for 100k use interval sweep on horizontal legs.
    let mut total_hspan: u64 = 0;
    let mut bends: u64 = 0;
    let mut live_edges: u64 = 0;
    let mut crossings: u64 = 0;

    // Sort spans by start_row for sweep-line crossing count.
    let mut sorted_spans = spans.to_vec();
    sorted_spans.sort_unstable_by_key(|s| s.start_row);
    let mut active: Vec<&LaneSpan> = Vec::new();
    let mut span_cursor = 0usize;

    for (i, row) in rows.iter().enumerate() {
        let row_u32 = i as u32;
        while span_cursor < sorted_spans.len() && sorted_spans[span_cursor].start_row <= row_u32 {
            active.push(&sorted_spans[span_cursor]);
            span_cursor += 1;
        }
        active.retain(|s| s.end_row >= row_u32);

        for conn in &row.connections {
            if conn.is_dangling {
                continue;
            }
            live_edges += 1;
            if conn.from_lane != conn.to_lane {
                bends += 1;
                let lo = conn.from_lane.min(conn.to_lane);
                let hi = conn.from_lane.max(conn.to_lane);
                total_hspan += (hi - lo) as u64;
                // Horizontal leg sits on child row (merge) or parent row (close);
                // count strictly interior vertical spans crossed at this row.
                for s in &active {
                    if s.lane > lo && s.lane < hi {
                        crossings += 1;
                    }
                }
            }
        }
    }

    QualityMetrics {
        peak_width: max_lane + 1,
        mean_width,
        crossings,
        total_hspan,
        bends,
        live_edges,
        span_count: spans.len(),
        active_lane_entries_equivalent,
        layout_stability,
    }
}

fn peak_rss_kib() -> u64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmHWM:") {
                    if let Some(kb) = rest.split_whitespace().next().and_then(|v| v.parse().ok()) {
                        return kb;
                    }
                }
            }
        }
    }
    0
}

fn load_real_repo(path: &Path, max: usize) -> Option<Vec<RawCommitNode>> {
    if !path.join(".git").exists() {
        return None;
    }
    let root = path.to_string_lossy();
    GitReader::read_commit_history_paged(&root, 0, max, None, None, RefScope::Named).ok()
}

fn bench_fixture(name: &str, commits: &[RawCommitNode], first_page: usize, step: usize) {
    if commits.is_empty() {
        println!("{name}: skipped (0 commits)");
        return;
    }
    let hint = MainlineHint::default();

    // 1. First window solve (single-shot)
    let first_slice = &commits[..commits.len().min(first_page)];
    let first_has_more = first_slice.len() < commits.len();
    let t0 = Instant::now();
    let mut solver = IncrementalLaneSolver::new(12);
    let p0: SolvedPage = solver.solve_first_page(first_slice, &hint, first_has_more);
    let first_ms = t0.elapsed().as_secs_f64() * 1_000.0;
    let first_bytes = serde_json::to_vec(&p0).expect("serialize p0").len();

    // Capture page 0 placements for layout-stability check.
    let p0_placements: Vec<(u32, u32)> = p0.rows.iter().map(|r| (r.lane, r.color_index)).collect();

    let mut all_rows = p0.rows;
    let mut all_spans = p0.lane_spans;
    let mut max_lane = p0.max_lane;
    let mut page_times_ms: Vec<f64> = Vec::new();
    let mut page_bytes: Vec<usize> = Vec::new();
    let mut total_seam_patches = 0usize;

    // 2. Incremental subsequent pages
    let mut offset = first_slice.len();
    while offset < commits.len() {
        let end = (offset + step).min(commits.len());
        let has_more = end < commits.len();
        let tp = Instant::now();
        let page = solver.solve_next_page(&commits[offset..end], has_more);
        let ms = tp.elapsed().as_secs_f64() * 1_000.0;
        let bytes = serde_json::to_vec(&page).expect("serialize page").len();
        page_times_ms.push(ms);
        page_bytes.push(bytes);
        total_seam_patches += page.seam_patches.len();
        for patch in &page.seam_patches {
            let conn = &mut all_rows[patch.row_index as usize].connections
                [patch.connection_index as usize];
            conn.to_lane = patch.to_lane;
            conn.to_row_offset = patch.to_row_offset;
            conn.color_index = patch.color_index;
            conn.is_dangling = patch.is_dangling;
        }
        all_rows.extend(page.rows);
        merge_spans(&mut all_spans, &page.lane_spans);
        max_lane = max_lane.max(page.max_lane);
        offset = end;
    }

    let stable_count = p0_placements
        .iter()
        .enumerate()
        .filter(|&(i, &(lane, color))| all_rows[i].lane == lane && all_rows[i].color_index == color)
        .count();
    let stability = if p0_placements.is_empty() {
        1.0
    } else {
        stable_count as f64 / p0_placements.len() as f64
    };

    let q = compute_quality_metrics(&all_rows, &all_spans, max_lane, stability);
    let total_inc_ms: f64 = first_ms + page_times_ms.iter().sum::<f64>();
    let total_wire_bytes: usize = first_bytes + page_bytes.iter().sum::<usize>();
    let max_page_ms = page_times_ms.iter().copied().fold(0.0_f64, f64::max);
    let mean_page_ms = if page_times_ms.is_empty() {
        0.0
    } else {
        page_times_ms.iter().sum::<f64>() / page_times_ms.len() as f64
    };

    println!("=== {name} ({} commits) ===", commits.len());
    println!(
        "  first {first_page} window : {first_ms:.2} ms | payload: {:.2} MiB ({first_bytes} B) | spans: {}",
        first_bytes as f64 / (1024.0 * 1024.0),
        all_spans.len()
    );
    if !page_times_ms.is_empty() {
        println!(
            "  incremental {step} pages ({} pages): mean {mean_page_ms:.2} ms | max {max_page_ms:.2} ms | total {total_inc_ms:.2} ms | seam_patches: {total_seam_patches} | total_wire: {:.2} MiB",
            page_times_ms.len(),
            total_wire_bytes as f64 / (1024.0 * 1024.0)
        );
    }
    println!(
        "  quality: peak_width={} mean_width={:.2} crossings={} bends={} hspan={} (mean {:.2}/bend) live_edges={} stability={:.4}",
        q.peak_width,
        q.mean_width,
        q.crossings,
        q.bends,
        q.total_hspan,
        if q.bends > 0 { q.total_hspan as f64 / q.bends as f64 } else { 0.0 },
        q.live_edges,
        q.layout_stability
    );
    println!(
        "  compression: {} lane_spans vs {} equivalent active_lanes entries ({:.1}x fewer)",
        q.span_count,
        q.active_lane_entries_equivalent,
        if q.span_count > 0 {
            q.active_lane_entries_equivalent as f64 / q.span_count as f64
        } else {
            0.0
        }
    );
}

fn main() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    println!("Incremental Lane Solver + lane_spans Benchmark");
    println!("Baseline targets (from task spec):");
    println!("  GitPulse (5k)        : 10.88 ms, 190,873 active_lanes entries");
    println!("  DevCouncil (5k)      :  7.30 ms, 283,452 active_lanes entries");
    println!("  Synth 100k (200 wt)  : 234.34 ms, 2,646,825 active_lanes entries\n");

    let gitpulse_path = std::env::var("GITPULSE_BENCH_GITPULSE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".."));
    if let Some(commits) = load_real_repo(&gitpulse_path, 5_000) {
        bench_fixture("GitPulse (5k)", &commits, 5_000, 10_000);
    } else {
        println!(
            "GitPulse (5k): skipped (repo not found at {})",
            gitpulse_path.display()
        );
    }

    let devcouncil_path = std::env::var("GITPULSE_BENCH_DEVCOUNCIL")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/app/DevCouncil"));
    if let Some(commits) = load_real_repo(&devcouncil_path, 5_000) {
        bench_fixture("DevCouncil (5k)", &commits, 5_000, 10_000);
    } else {
        println!(
            "DevCouncil (5k): skipped (repo not found at {})",
            devcouncil_path.display()
        );
    }

    let synth = synthetic_worktree_history(100_000, 200);
    bench_fixture("Synth 100k (200 wt)", &synth, 5_000, 10_000);

    let rss_kib = peak_rss_kib();
    if rss_kib > 0 {
        println!(
            "\nPeak RSS (VmHWM): {:.2} MiB ({rss_kib} KiB)",
            rss_kib as f64 / 1024.0
        );
    }
}
