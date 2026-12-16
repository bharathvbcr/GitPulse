//! Benchmark comparing `GraphOrder::MainlineFirst`, `Topo`, `Date`, and
//! `AuthorDate` across:
//! 1. The real `bharathvbcr/GitPulse` repository (`RefScope::Named`, `n = 1,000`
//!    and `n = 5,000`),
//! 2. A large monorepo synthetic fixture (20k commits, 80 branches),
//! 3. A 100k+ commit many-branch synthetic fixture (105k commits, 120 branches).
//!
//! Reports `head_row`, `fallback`, crossings, max lanes, mean & max lane width,
//! total edge length, bends, stability churn, sort time, solve time, and memory.
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --no-default-features --bench graph_order`
//! Pass `--visual` to also print an ASCII before/after comparison of the top rows.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

use waylode_lib::engine::git_reader::{GitReader, HistoryWalkFilter};
use waylode_lib::graph::{
    list_ref_decorations, reorder_mainline_first, GraphOrder, LaneSolver, MainlineHint,
    RawCommitNode, RefDecoration, RefKind, RefScope, SolvedGraph, VisualCommitRow,
};

#[derive(Debug, Clone)]
struct Metrics {
    label: String,
    rows: usize,
    head_row: isize,
    fallback: bool,
    crossings: u64,
    max_lanes: u32,
    mean_width: f64,
    max_width: usize,
    edge_length: u64,
    bends: u64,
    stability_churn_pct: f64,
    sort_ms: f64,
    solve_ms: f64,
    mem_mib: f64,
}

fn current_rss_bytes() -> u64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(statm) = std::fs::read_to_string("/proc/self/statm") {
            if let Some(rss_pages) = statm
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u64>().ok())
            {
                return rss_pages * 4096;
            }
        }
        0
    }
    #[cfg(not(target_os = "linux"))]
    {
        0
    }
}

/// Counts horizontal connector crossings: for each live edge `(from_lane -> to_lane)`
/// with `from_lane != to_lane`, counts how many active lanes at the horizontal
/// peel/close row lie strictly between `min(from_lane, to_lane)` and `max(from_lane, to_lane)`.
fn count_crossings(rows: &[VisualCommitRow]) -> u64 {
    let mut crossings = 0u64;
    for (i, row) in rows.iter().enumerate() {
        for conn in &row.connections {
            if conn.is_dangling || conn.from_lane == conn.to_lane {
                continue;
            }
            let lo = conn.from_lane.min(conn.to_lane);
            let hi = conn.from_lane.max(conn.to_lane);
            // A merge peel crosses horizontally at the child row; a closing
            // connector crosses horizontally at the target row.
            let cross_row = if conn.is_merge {
                i
            } else {
                (i + conn.to_row_offset as usize).min(rows.len().saturating_sub(1))
            };
            let active = &rows[cross_row].active_lanes;
            // Binary search on strictly ascending `active_lanes`.
            let start = active.partition_point(|&l| l <= lo);
            let end = active.partition_point(|&l| l < hi);
            crossings += end.saturating_sub(start) as u64;
        }
    }
    crossings
}

fn compute_stability_churn_pct(
    base_commits: &[RawCommitNode],
    base_rows: &[VisualCommitRow],
    hint: &MainlineHint,
    order: GraphOrder,
) -> f64 {
    if base_commits.len() < 2 {
        return 0.0;
    }
    // Compare the previous window (without row 0) against the current window
    // (with row 0) to measure how many shared commits change lane on arrival.
    let prev_commits = base_commits[1..].to_vec();
    let ordered_prev = if order == GraphOrder::MainlineFirst {
        reorder_mainline_first(prev_commits, hint)
    } else {
        prev_commits
    };
    let solved_prev = LaneSolver::new(12).solve_with_mainline_reporting(&ordered_prev, hint);

    let lane_before: HashMap<&str, u32> = solved_prev
        .rows
        .iter()
        .map(|r| (r.id.as_str(), r.lane))
        .collect();
    let mut shared = 0usize;
    let mut moved = 0usize;
    for row in base_rows {
        if let Some(&old_lane) = lane_before.get(row.id.as_str()) {
            shared += 1;
            if old_lane != row.lane {
                moved += 1;
            }
        }
    }
    if shared == 0 {
        0.0
    } else {
        (moved as f64 / shared as f64) * 100.0
    }
}

fn measure(
    label: &str,
    raw_commits: &[RawCommitNode],
    hint: &MainlineHint,
    head_id: Option<&str>,
    order: GraphOrder,
) -> (Metrics, SolvedGraph) {
    let rss_before = current_rss_bytes();
    let t_sort = Instant::now();
    let ordered = if order == GraphOrder::MainlineFirst {
        reorder_mainline_first(raw_commits.to_vec(), hint)
    } else {
        raw_commits.to_vec()
    };
    let sort_ms = t_sort.elapsed().as_secs_f64() * 1000.0;

    let t_solve = Instant::now();
    let solved = LaneSolver::new(12).solve_with_mainline_reporting(&ordered, hint);
    let solve_ms = t_solve.elapsed().as_secs_f64() * 1000.0;
    let rss_after = current_rss_bytes();

    let rows = &solved.rows;
    let head_row = head_id
        .and_then(|h| rows.iter().position(|r| r.id == h))
        .map(|i| i as isize)
        .unwrap_or(-1);
    let crossings = count_crossings(rows);
    let max_lanes = rows
        .iter()
        .flat_map(|r| std::iter::once(r.lane).chain(r.active_lanes.iter().copied()))
        .max()
        .map(|m| m + 1)
        .unwrap_or(0);
    let max_width = rows.iter().map(|r| r.active_lanes.len()).max().unwrap_or(0);
    let mean_width = if rows.is_empty() {
        0.0
    } else {
        rows.iter()
            .map(|r| r.active_lanes.len() as f64)
            .sum::<f64>()
            / rows.len() as f64
    };
    let mut edge_length = 0u64;
    let mut bends = 0u64;
    for row in rows {
        for conn in &row.connections {
            if !conn.is_dangling {
                edge_length += conn.to_row_offset as u64;
                if conn.from_lane != conn.to_lane {
                    bends += 1;
                }
            }
        }
    }
    let stability_churn_pct = compute_stability_churn_pct(raw_commits, rows, hint, order);
    // Estimate per-solve memory footprint (RSS delta when positive, else approximate vec bytes).
    let approx_bytes = (ordered.len() * std::mem::size_of::<RawCommitNode>())
        + (rows.len() * std::mem::size_of::<VisualCommitRow>())
        + rows
            .iter()
            .map(|r| {
                (r.active_lanes.len() * 8)
                    + (r.connections.len()
                        * std::mem::size_of::<waylode_lib::graph::LaneConnection>())
            })
            .sum::<usize>();
    let mem_bytes = rss_after
        .saturating_sub(rss_before)
        .max(approx_bytes as u64);

    let metrics = Metrics {
        label: label.to_string(),
        rows: rows.len(),
        head_row,
        fallback: solved.mainline_fallback,
        crossings,
        max_lanes,
        mean_width,
        max_width,
        edge_length,
        bends,
        stability_churn_pct,
        sort_ms,
        solve_ms,
        mem_mib: mem_bytes as f64 / (1024.0 * 1024.0),
    };
    (metrics, solved)
}

fn print_header(title: &str) {
    println!("\n=== {title} ===");
    println!(
        "{:<16} {:>6} {:>8} {:>8} {:>10} {:>6} {:>9} {:>8} {:>11} {:>8} {:>8} {:>8} {:>8} {:>8}",
        "mode",
        "rows",
        "head_row",
        "fallback",
        "crossings",
        "lanes",
        "mean_w",
        "max_w",
        "edge_len",
        "bends",
        "churn%",
        "sort_ms",
        "solv_ms",
        "mem_MiB"
    );
}

fn print_metrics(m: &Metrics) {
    println!(
        "{:<16} {:>6} {:>8} {:>8} {:>10} {:>6} {:>9.2} {:>8} {:>11} {:>8} {:>7.2}% {:>8.2} {:>8.2} {:>8.2}",
        m.label,
        m.rows,
        m.head_row,
        m.fallback,
        m.crossings,
        m.max_lanes,
        m.mean_width,
        m.max_width,
        m.edge_length,
        m.bends,
        m.stability_churn_pct,
        m.sort_ms,
        m.solve_ms,
        m.mem_mib
    );
}

/// Builds a synthetic many-branch fixture in `--date-order` and `--topo-order`
/// views: a long mainline with periodic merged feature branches plus deep
/// unmerged remote branches with recent timestamps.
fn build_synthetic_fixture(
    total_commits: usize,
    num_branches: usize,
    deep_unmerged_len: usize,
) -> (Vec<RawCommitNode>, Vec<RawCommitNode>, MainlineHint, String) {
    let mut commits: Vec<RawCommitNode> = Vec::with_capacity(total_commits);
    let mainline_len = total_commits / 2;
    let base_ts = 1_700_000_000i64;

    // 1. Mainline backbone (m_0 is oldest, m_{mainline_len-1} is tip).
    for i in 0..mainline_len {
        let parents = if i == 0 {
            Vec::new()
        } else {
            vec![format!("m_{}", i - 1)]
        };
        commits.push(RawCommitNode {
            id: format!("m_{i}"),
            parent_ids: parents,
            timestamp: base_ts + (i as i64) * 10,
            author_name: "Main".into(),
            author_email: "main@example.com".into(),
            summary: format!("main commit {i}"),
        });
    }

    let mut remaining = total_commits - mainline_len;
    let mut ts_cursor = base_ts + (mainline_len as i64) * 10;

    // 2. Deep unmerged remote branch forked from mainline with newer timestamps.
    let deep_len = deep_unmerged_len.min(remaining);
    let fork_at = mainline_len.saturating_sub(deep_len.min(mainline_len / 2));
    for i in 0..deep_len {
        let parent = if i == 0 {
            format!("m_{fork_at}")
        } else {
            format!("remote_deep_{}", i - 1)
        };
        ts_cursor += 5;
        commits.push(RawCommitNode {
            id: format!("remote_deep_{i}"),
            parent_ids: vec![parent],
            timestamp: ts_cursor,
            author_name: "Remote".into(),
            author_email: "remote@example.com".into(),
            summary: format!("remote deep {i}"),
        });
    }
    remaining -= deep_len;

    // 3. Remaining branches distributed along mainline (mix of merged and unmerged).
    let per_branch = (remaining / num_branches.max(1)).max(1);
    let mut b = 0usize;
    while remaining > 0 {
        let len = per_branch.min(remaining);
        let fork = ((b * 997) % mainline_len.max(1)).min(mainline_len.saturating_sub(1));
        for k in 0..len {
            let parent = if k == 0 {
                format!("m_{fork}")
            } else {
                format!("b{b}_{}", k - 1)
            };
            let ts = base_ts + (fork as i64) * 10 + (k as i64 + 1) * 3;
            commits.push(RawCommitNode {
                id: format!("b{b}_{k}"),
                parent_ids: vec![parent],
                timestamp: ts,
                author_name: "Branch".into(),
                author_email: "branch@example.com".into(),
                summary: format!("branch {b} commit {k}"),
            });
        }
        // Attach half of the branches as merges into mainline.
        if b % 2 == 0 {
            let merge_target = (fork + len + 2).min(mainline_len.saturating_sub(1));
            if merge_target > fork {
                commits[merge_target]
                    .parent_ids
                    .push(format!("b{b}_{}", len - 1));
            }
        }
        remaining -= len;
        b += 1;
    }

    let main_tip = format!("m_{}", mainline_len - 1);
    let hint = MainlineHint {
        branch_tips: vec![main_tip.clone()],
        fallback_tip: Some(main_tip.clone()),
    };

    // Produce a valid `--date-order` topological sort (priority by timestamp descending)
    // and a `--topo-order` LIFO topological sort (deep unmerged branch drained first).
    let date_ordered = topo_sort_by_timestamp(&commits);
    let topo_ordered = reorder_mainline_first(commits, &MainlineHint::default());
    (date_ordered, topo_ordered, hint, main_tip)
}

fn topo_sort_by_timestamp(commits: &[RawCommitNode]) -> Vec<RawCommitNode> {
    use std::collections::BinaryHeap;
    let n = commits.len();
    let row_of: HashMap<&str, usize> = commits
        .iter()
        .enumerate()
        .map(|(i, c)| (c.id.as_str(), i))
        .collect();
    let mut parents_of: Vec<Vec<usize>> = Vec::with_capacity(n);
    let mut in_degree = vec![0usize; n];
    for c in commits {
        let mut ps = Vec::with_capacity(c.parent_ids.len());
        for pid in &c.parent_ids {
            if let Some(&p) = row_of.get(pid.as_str()) {
                if !ps.contains(&p) {
                    ps.push(p);
                    in_degree[p] += 1;
                }
            }
        }
        parents_of.push(ps);
    }
    let mut heap: BinaryHeap<(i64, usize)> = BinaryHeap::new();
    for (i, &deg) in in_degree.iter().enumerate() {
        if deg == 0 {
            heap.push((commits[i].timestamp, i));
        }
    }
    let mut out = Vec::with_capacity(n);
    while let Some((_, u)) = heap.pop() {
        out.push(commits[u].clone());
        for &p in &parents_of[u] {
            in_degree[p] -= 1;
            if in_degree[p] == 0 {
                heap.push((commits[p].timestamp, p));
            }
        }
    }
    out
}

fn build_hint_from_refs(
    refs: &[RefDecoration],
    default_branch: Option<&str>,
    head_id: Option<&str>,
) -> MainlineHint {
    let mut names: Vec<&str> = Vec::new();
    if let Some(d) = default_branch {
        names.push(d);
    }
    for fallback in ["main", "master", "trunk", "develop"] {
        if !names.contains(&fallback) {
            names.push(fallback);
        }
    }
    let mut branch_tips = Vec::new();
    for name in names {
        let locals: Vec<&RefDecoration> = refs
            .iter()
            .filter(|r| r.kind == RefKind::Local && r.name == name)
            .collect();
        let remotes: Vec<&RefDecoration> = refs
            .iter()
            .filter(|r| {
                r.kind == RefKind::Remote
                    && r.name.split_once('/').map(|(_, short)| short) == Some(name)
            })
            .collect();
        if locals.is_empty() && remotes.is_empty() {
            continue;
        }
        for r in locals.into_iter().chain(remotes) {
            branch_tips.push(r.commit_id.clone());
        }
        break;
    }
    MainlineHint {
        branch_tips,
        fallback_tip: head_id.map(String::from),
    }
}

fn print_ascii_preview(title: &str, rows: &[VisualCommitRow], head_id: Option<&str>, limit: usize) {
    println!("\n--- {title} (top {limit} rows) ---");
    for (i, row) in rows.iter().take(limit).enumerate() {
        let max_col = row
            .active_lanes
            .iter()
            .copied()
            .max()
            .unwrap_or(row.lane)
            .min(12) as usize;
        let active: HashSet<u32> = row.active_lanes.iter().copied().collect();
        let mut graph = String::with_capacity((max_col + 1) * 2);
        for col in 0..=max_col {
            let c = col as u32;
            if c == row.lane {
                graph.push(if row.is_mainline { 'M' } else { '*' });
            } else if active.contains(&c) {
                graph.push('|');
            } else {
                graph.push(' ');
            }
            graph.push(' ');
        }
        let head_tag = if head_id == Some(row.id.as_str()) {
            " <-- HEAD"
        } else {
            ""
        };
        let short_id = &row.id[..row.id.len().min(9)];
        let short_sum: String = row.summary.chars().take(48).collect();
        println!(
            "{i:>4}  {graph:<26} {short_id} (lane {:>2}) {short_sum}{head_tag}",
            row.lane
        );
    }
}

fn bench_real_repo(repo_path: &str, visual: bool) {
    let head_id = GitReader::head_id(repo_path).ok();
    let default_branch = GitReader::default_branch_name(repo_path).ok().flatten();
    let refs = list_ref_decorations(repo_path, RefScope::Named)
        .map(|l| l.decorations)
        .unwrap_or_default();
    let hint = build_hint_from_refs(&refs, default_branch.as_deref(), head_id.as_deref());

    for window in [1_000usize, 5_000usize] {
        print_header(&format!(
            "Real repo: {repo_path} (n = {window}, RefScope::Named)"
        ));
        for (label, order) in [
            ("topo (base)", GraphOrder::Topo),
            ("mainline_first", GraphOrder::MainlineFirst),
            ("date", GraphOrder::Date),
            ("author_date", GraphOrder::AuthorDate),
        ] {
            let commits = GitReader::read_commit_history_paged_filtered(
                repo_path,
                0,
                window,
                HistoryWalkFilter {
                    revision: None,
                    path: None,
                    scope: RefScope::Named,
                    order,
                },
            )
            .expect("read repo history");
            let (m, solved) = measure(label, &commits, &hint, head_id.as_deref(), order);
            print_metrics(&m);
            if visual
                && window == 1_000
                && matches!(order, GraphOrder::Topo | GraphOrder::MainlineFirst)
            {
                print_ascii_preview(
                    &format!("{label} n={window}"),
                    &solved.rows,
                    head_id.as_deref(),
                    32,
                );
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let visual = args.iter().any(|a| a == "--visual");
    let explicit_repo = args
        .windows(2)
        .find(|w| w[0] == "--repo")
        .map(|w| w[1].clone());

    let repo_path = explicit_repo.or_else(|| {
        let candidate = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
        candidate
            .join(".git")
            .exists()
            .then(|| candidate.to_string_lossy().into_owned())
    });

    if let Some(path) = repo_path {
        bench_real_repo(&path, visual);
    }

    // Fixture 2: Large monorepo synthetic fixture (20k commits, 80 branches).
    {
        let (date_raw, topo_raw, hint, main_tip) = build_synthetic_fixture(20_000, 80, 1_500);
        let window = 5_000;
        print_header("Synthetic monorepo fixture (20k commits, 80 branches, n = 5,000)");
        let (m_topo, _) = measure(
            "topo (base)",
            &topo_raw[..window],
            &hint,
            Some(&main_tip),
            GraphOrder::Topo,
        );
        print_metrics(&m_topo);
        let (m_mf, _) = measure(
            "mainline_first",
            &date_raw[..window],
            &hint,
            Some(&main_tip),
            GraphOrder::MainlineFirst,
        );
        print_metrics(&m_mf);
        let (m_date, _) = measure(
            "date",
            &date_raw[..window],
            &hint,
            Some(&main_tip),
            GraphOrder::Date,
        );
        print_metrics(&m_date);
    }

    // Fixture 3: 100k+ commit many-branch synthetic fixture (105k commits, 120 branches).
    {
        let (date_raw, topo_raw, hint, main_tip) = build_synthetic_fixture(105_000, 120, 4_000);
        print_header("Synthetic 100k+ fixture (105,000 commits, 120 branches, full window)");
        let (m_topo, _) = measure(
            "topo (base)",
            &topo_raw,
            &hint,
            Some(&main_tip),
            GraphOrder::Topo,
        );
        print_metrics(&m_topo);
        let (m_mf, _) = measure(
            "mainline_first",
            &date_raw,
            &hint,
            Some(&main_tip),
            GraphOrder::MainlineFirst,
        );
        print_metrics(&m_mf);
        let (m_date, _) = measure("date", &date_raw, &hint, Some(&main_tip), GraphOrder::Date);
        print_metrics(&m_date);
    }
}
