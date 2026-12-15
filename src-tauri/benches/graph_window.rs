//! What one graph window costs once git has answered: assembling and
//! lane-solving it, serializing it, decoding it, and the size of the
//! `unchanged` answer that replaces the payload when a revision token still
//! names the state, plus layout-quality and coloring-conflict metrics across
//! real-repo, monorepo-shaped, and 5k / 30k / 100k synthetic fixtures.
//!
//! Run with `cargo bench --manifest-path src-tauri/Cargo.toml --bench graph_window`
//! (`-- --smoke` for 3 samples, `-- --json <path>` for the report).
//! Set `GRAPH_BENCH_MONOREPO=/path/to/repo` to load a real external monorepo
//! instead of the synthetic monorepo-shaped 5k fixture.
//!
//! Rows, at 5k / 30k / 100k commits:
//!
//! * `assemble`: `assemble_commit_graph` on generated history, which is the
//!   lane solve (`LaneSolver::solve_with_mainline`) plus the mainline lookup
//!   and the payload around it. Counters: rows, connections, layout & coloring
//!   metrics.
//! * `serialize`: `serde_json::to_vec` of that payload, as the IPC layer does
//!   before it hands the bytes to the WebView. Counter: `payload_bytes`.
//! * `decode`: `serde_json::from_slice` into a `Value`, a stand-in for the
//!   WebView's `JSON.parse`.
//! * `unchanged payload serialize`: serializing a hand-built `unchanged`
//!   struct.
//! * `solve repo 5k`: `LaneSolver::solve_with_mainline` on up to 5,000 commits
//!   from this repository (with full layout, coloring, and memory metrics).
//! * `solve monorepo 5k`: `LaneSolver::solve_with_mainline` on a dense
//!   monorepo-shaped 5,000-commit history (or `GRAPH_BENCH_MONOREPO`).
//! * `solve first_window 5k` and `solve incremental 10k`: first-window vs
//!   expanded-window solve time and prefix lane stability score.

mod common;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Command;

use common::{interleave, Case, Report, Sample};
use waylode_lib::analyzer::CommitFilter;
use waylode_lib::commands::{assemble_commit_graph, CommitGraphPayload, GraphNotes};
use waylode_lib::graph::{
    LaneSolver, MainlineHint, RawCommitNode, VisualCommitRow, MAINLINE_COLOR, MAINLINE_COLUMN,
};
use waylode_lib::procguard::LockedSpawn;

const SIZES: [(&str, usize); 3] = [("5k", 5_000), ("30k", 30_000), ("100k", 100_000)];
const ADJACENT_REUSE_ROWS: usize = 2;

fn node(n: usize, parents: Vec<String>) -> RawCommitNode {
    RawCommitNode {
        id: format!("{n:040x}"),
        parent_ids: parents,
        timestamp: 1_700_000_000 + n as i64,
        author_name: "Ada Lovelace".to_string(),
        author_email: "ada.lovelace@example.com".to_string(),
        summary: format!("fix(graph): keep lane {n} straight across the merge window"),
    }
}

/// Newest first, `count` commits: ids count down from `count`, parents are the
/// next lower id (first parent the mainline), and every 12th mainline commit
/// is a merge of a three-commit side branch.
fn history(count: usize) -> Vec<RawCommitNode> {
    let mut commits = Vec::with_capacity(count);
    let mut next = count;
    while next > 0 && commits.len() < count {
        if next > 5 && next.is_multiple_of(12) {
            commits.push(node(
                next,
                vec![format!("{:040x}", next - 4), format!("{:040x}", next - 1)],
            ));
            commits.push(node(next - 1, vec![format!("{:040x}", next - 2)]));
            commits.push(node(next - 2, vec![format!("{:040x}", next - 3)]));
            commits.push(node(next - 3, vec![format!("{:040x}", next - 4)]));
            next -= 4;
        } else {
            let parents = if next > 1 {
                vec![format!("{:040x}", next - 1)]
            } else {
                Vec::new()
            };
            commits.push(node(next, parents));
            next -= 1;
        }
    }
    commits.truncate(count);
    commits
}

/// Deterministic monorepo-shaped tangled history: multiple concurrent
/// integration rails, stacked short-lived branches that recycle columns
/// aggressively, and cross-merges that exhaust the 12-color palette.
fn monorepo_history(count: usize) -> Vec<RawCommitNode> {
    const RAILS: usize = 16;
    let mut state: u64 = 0xD1B5_4A32_D192_ED03;
    let mut next_u64 = || -> u64 {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        state
    };

    // Build oldest-first then reverse so parents always sit below children.
    let mut commits: Vec<RawCommitNode> = Vec::with_capacity(count);
    let mut rail_heads: [Option<usize>; RAILS] = [None; RAILS];
    for idx in 0..count {
        let rail = if idx == 0 {
            0
        } else {
            let r = (next_u64() % 100) as usize;
            if r < 22 {
                0
            } else {
                1 + (next_u64() as usize % (RAILS - 1))
            }
        };
        let mut parents: Vec<String> = Vec::new();
        if let Some(prev) = rail_heads[rail] {
            parents.push(format!("{prev:040x}"));
        } else if let Some(main_head) = rail_heads[0] {
            parents.push(format!("{main_head:040x}"));
        }
        // ~24% merges across rails, plus occasional 3-parent merges.
        if idx > 4 && (next_u64() % 100) < 24 {
            let other = (next_u64() as usize) % RAILS;
            if other != rail {
                if let Some(other_head) = rail_heads[other] {
                    let pid = format!("{other_head:040x}");
                    if !parents.contains(&pid) {
                        parents.push(pid);
                    }
                    // Retire short-lived feature rails after merging into main
                    // so columns churn and recycle densely.
                    if rail == 0 && other > 4 && (next_u64() % 100) < 70 {
                        rail_heads[other] = None;
                    }
                }
            }
        }
        rail_heads[rail] = Some(idx);
        commits.push(node(idx, parents));
    }
    commits.reverse();
    commits
}

/// Loads up to `max_commits` from a git repository in `--topo-order` along
/// named refs (`--branches --tags --remotes`), returning `(commits, hint)`.
fn load_git_repo_history(
    repo_dir: &Path,
    max_commits: usize,
) -> Option<(Vec<RawCommitNode>, MainlineHint)> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args([
            "log",
            "--topo-order",
            "--branches",
            "--tags",
            "--remotes",
            &format!("--max-count={max_commits}"),
            "--format=%H%x1f%P%x1f%at%x1f%an%x1f%ae%x1f%s",
        ])
        .output_locked()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8(output.stdout).ok()?;
    let mut commits = Vec::new();
    for line in stdout.lines() {
        let mut parts = line.split('\x1f');
        let id = parts.next()?.to_string();
        let parents_str = parts.next().unwrap_or("");
        let timestamp = parts
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        let author_name = parts.next().unwrap_or("").to_string();
        let author_email = parts.next().unwrap_or("").to_string();
        let summary = parts.next().unwrap_or("").to_string();
        let parent_ids = if parents_str.is_empty() {
            Vec::new()
        } else {
            parents_str.split(' ').map(String::from).collect()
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
    if commits.is_empty() {
        return None;
    }
    let resolve_ref = |rev: &str| -> Option<String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .args(["rev-parse", "--verify", rev])
            .output_locked()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
        (!s.is_empty()).then_some(s)
    };
    let mut branch_tips = Vec::new();
    for candidate in [
        "refs/heads/main",
        "refs/remotes/origin/main",
        "refs/heads/master",
    ] {
        if let Some(oid) = resolve_ref(candidate) {
            branch_tips.push(oid);
        }
    }
    let fallback_tip = resolve_ref("HEAD");
    Some((
        commits,
        MainlineHint {
            branch_tips,
            fallback_tip,
        },
    ))
}

#[derive(Default, Clone, Copy)]
struct LayoutMetrics {
    lanes: u64,
    mean_width: f64,
    crossings: u64,
    edge_length_mean: f64,
    bends: u64,
    stability_score: f64,
    memory_bytes: u64,
    mainline_color_leaks: u64,
    zero_gap_recycles: u64,
    recycle_avoid_violations: u64,
    adjacent_same_color_rows: u64,
    matching_merge_or_close_edges: u64,
}

fn estimate_rows_memory_bytes(rows: &[VisualCommitRow]) -> u64 {
    let mut bytes = std::mem::size_of_val(rows);
    for r in rows {
        bytes += r.id.capacity()
            + r.summary.capacity()
            + r.author_name.capacity()
            + r.author_email.capacity()
            + r.parent_ids.capacity() * std::mem::size_of::<String>()
            + r.parent_ids.iter().map(String::capacity).sum::<usize>()
            + r.active_lanes.capacity() * std::mem::size_of::<u32>()
            + r.active_lane_colors.capacity() * std::mem::size_of::<u32>()
            + r.connections.capacity() * std::mem::size_of::<waylode_lib::graph::LaneConnection>();
    }
    bytes as u64
}

fn measure_layout(rows: &[VisualCommitRow]) -> LayoutMetrics {
    if rows.is_empty() {
        return LayoutMetrics::default();
    }
    let n = rows.len();
    let max_lane = rows
        .iter()
        .flat_map(|r| {
            std::iter::once(r.lane)
                .chain(r.active_lanes.iter().copied())
                .chain(r.connections.iter().map(|c| c.to_lane))
        })
        .max()
        .unwrap_or(0);
    let lanes = u64::from(max_lane) + 1;

    let total_active: usize = rows.iter().map(|r| r.active_lanes.len()).sum();
    let mean_width = total_active as f64 / n as f64;

    let mut crossings: u64 = 0;
    let mut edge_len_sum: u64 = 0;
    let mut live_edges: u64 = 0;
    let mut bends: u64 = 0;
    let mut straight_first_parents: u64 = 0;
    let mut live_first_parents: u64 = 0;
    let mut mainline_color_leaks: u64 = 0;
    let mut adjacent_same_color_rows: u64 = 0;
    let mut matching_merge_or_close_edges: u64 = 0;

    // Reconstruct non-mainline segment intervals (alloc_from, alloc_until, color)
    // per column to count zero-gap recycles and recycle-avoid violations.
    let mut col_intervals: BTreeMap<u32, Vec<(usize, usize, u32)>> = BTreeMap::new();
    let mut active_seg_end: HashMap<u32, usize> = HashMap::new();

    for (i, row) in rows.iter().enumerate() {
        if !row.is_mainline && row.color_index == MAINLINE_COLOR {
            mainline_color_leaks += 1;
        }
        if row.active_lanes.windows(2).enumerate().any(|(j, w)| {
            w[0] + 1 == w[1] && row.active_lane_colors[j] == row.active_lane_colors[j + 1]
        }) {
            adjacent_same_color_rows += 1;
        }

        // Track column occupancy intervals from row + connectors.
        let mut mark = |col: u32, from: usize, until: usize, color: u32| {
            if col == MAINLINE_COLUMN {
                return;
            }
            let entry = col_intervals.entry(col).or_default();
            if let Some(&prev_end) = active_seg_end.get(&col) {
                if from <= prev_end {
                    if let Some(last) = entry.last_mut() {
                        last.1 = last.1.max(until);
                    }
                    active_seg_end.insert(col, prev_end.max(until));
                    return;
                }
            }
            entry.push((from, until, color));
            active_seg_end.insert(col, until);
        };

        // Mark this row's own lane (and any active pass-throughs).
        for (idx, &col) in row.active_lanes.iter().enumerate() {
            mark(col, i, i, row.active_lane_colors[idx]);
        }
        mark(row.lane, i, i, row.color_index);

        for (k, conn) in row.connections.iter().enumerate() {
            if conn.is_dangling {
                let below = (i + 1).min(n - 1);
                mark(conn.from_lane, i, below, conn.color_index);
                continue;
            }
            let target = i + conn.to_row_offset as usize;
            if target >= n {
                continue;
            }
            live_edges += 1;
            edge_len_sum += u64::from(conn.to_row_offset);
            if k == 0 {
                live_first_parents += 1;
                if conn.from_lane == conn.to_lane {
                    straight_first_parents += 1;
                }
            }
            if conn.from_lane != conn.to_lane {
                bends += 1;
                let lo = conn.from_lane.min(conn.to_lane);
                let hi = conn.from_lane.max(conn.to_lane);
                crossings += row
                    .active_lanes
                    .iter()
                    .filter(|&&l| l > lo && l < hi)
                    .count() as u64;
                if row.color_index == rows[target].color_index {
                    matching_merge_or_close_edges += 1;
                }
            }
            let edge_col = if conn.is_merge {
                conn.to_lane
            } else {
                conn.from_lane
            };
            mark(edge_col, i, target, conn.color_index);
        }
    }

    let mut zero_gap_recycles: u64 = 0;
    let mut recycle_avoid_violations: u64 = 0;
    for intervals in col_intervals.values() {
        for pair in intervals.windows(2) {
            let prev_until = pair[0].1;
            let prev_color = pair[0].2;
            let next_from = pair[1].0;
            let next_color = pair[1].2;
            if next_from == prev_until + 1 {
                zero_gap_recycles += 1;
            }
            if next_from <= prev_until.saturating_add(ADJACENT_REUSE_ROWS)
                && next_color == prev_color
            {
                recycle_avoid_violations += 1;
            }
        }
    }

    let edge_length_mean = if live_edges > 0 {
        edge_len_sum as f64 / live_edges as f64
    } else {
        0.0
    };
    let stability_score = if live_first_parents > 0 {
        straight_first_parents as f64 / live_first_parents as f64
    } else {
        1.0
    };

    LayoutMetrics {
        lanes,
        mean_width,
        crossings,
        edge_length_mean,
        bends,
        stability_score,
        memory_bytes: estimate_rows_memory_bytes(rows),
        mainline_color_leaks,
        zero_gap_recycles,
        recycle_avoid_violations,
        adjacent_same_color_rows,
        matching_merge_or_close_edges,
    }
}

fn attach_layout_metrics(sample: Sample, m: LayoutMetrics) -> Sample {
    sample
        .counter("lanes", m.lanes)
        .counter("crossings", m.crossings)
        .counter("bends", m.bends)
        .counter("memory_bytes", m.memory_bytes)
        .counter("mainline_color_leaks", m.mainline_color_leaks)
        .counter("zero_gap_recycles", m.zero_gap_recycles)
        .counter("recycle_avoid_violations", m.recycle_avoid_violations)
        .counter("adjacent_same_color_rows", m.adjacent_same_color_rows)
        .counter(
            "matching_merge_or_close_edges",
            m.matching_merge_or_close_edges,
        )
        .metric("mean_width", m.mean_width)
        .metric("edge_length_mean", m.edge_length_mean)
        .metric("stability_score", m.stability_score)
}

fn assemble(commits: &[RawCommitNode]) -> CommitGraphPayload {
    assemble_commit_graph(
        commits.to_vec(),
        commits.len(),
        &CommitFilter::default(),
        Vec::new(),
        Some("main"),
        commits.first().map(|c| c.id.clone()),
        GraphNotes::default(),
    )
}

fn main() {
    let mut report = Report::new("graph_window");
    let opts = &report.opts;

    let fixtures: Vec<(&str, Vec<RawCommitNode>)> = SIZES
        .iter()
        .map(|(label, count)| (*label, history(*count)))
        .collect();
    let payloads: Vec<CommitGraphPayload> = fixtures.iter().map(|(_, c)| assemble(c)).collect();
    let encoded: Vec<Vec<u8>> = payloads
        .iter()
        .map(|p| serde_json::to_vec(p).expect("serialize payload"))
        .collect();
    let unchanged = CommitGraphPayload {
        rows: Vec::new(),
        head_id: fixtures[0].1.first().map(|c| c.id.clone()),
        refs: Vec::new(),
        has_more: false,
        warnings: Vec::new(),
        notices: Vec::new(),
        mainline_id: None,
        mainline_name: None,
        graph_token: Some("0123456789abcdef".to_string()),
        unchanged: true,
        window_unchanged: false,
    };

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap_or_else(|| Path::new("."));
    let repo_fixture = load_git_repo_history(repo_root, 5_000);
    let monorepo_fixture = std::env::var("GRAPH_BENCH_MONOREPO")
        .ok()
        .and_then(|p| load_git_repo_history(Path::new(&p), 5_000))
        .unwrap_or_else(|| (monorepo_history(5_000), MainlineHint::default()));

    // First-window (5k) vs incremental expanded window (10k) from the 30k fixture.
    let first_window_commits = fixtures[1].1[..5_000].to_vec();
    let incremental_commits = fixtures[1].1[..10_000].to_vec();
    let first_window_rows = LaneSolver::new(12).solve(&first_window_commits);
    let incremental_rows = LaneSolver::new(12).solve(&incremental_commits);
    let prefix_unchanged = first_window_rows
        .iter()
        .zip(incremental_rows.iter())
        .filter(|(a, b)| a.lane == b.lane)
        .count();
    let incremental_stability = prefix_unchanged as f64 / first_window_rows.len().max(1) as f64;

    let mut cases: Vec<Case> = Vec::new();
    for (index, (label, commits)) in fixtures.iter().enumerate() {
        let payload = &payloads[index];
        let bytes = &encoded[index];
        let quality = measure_layout(&payload.rows);
        cases.push(Case::new(format!("assemble {label}"), move || {
            let payload = assemble(commits);
            let connections: usize = payload.rows.iter().map(|r| r.connections.len()).sum();
            std::hint::black_box(&payload);
            attach_layout_metrics(
                Sample::default()
                    .counter("rows", payload.rows.len() as u64)
                    .counter("connections", connections as u64),
                quality,
            )
        }));
        cases.push(Case::new(format!("serialize {label}"), move || {
            let out = serde_json::to_vec(payload).expect("serialize");
            std::hint::black_box(&out);
            Sample::default()
                .counter("rows", payload.rows.len() as u64)
                .counter("payload_bytes", out.len() as u64)
        }));
        cases.push(Case::new(format!("decode {label}"), move || {
            let value: serde_json::Value = serde_json::from_slice(bytes).expect("decode");
            std::hint::black_box(&value);
            Sample::default().counter("payload_bytes", bytes.len() as u64)
        }));
    }
    cases.push(Case::new("unchanged payload serialize", || {
        let out = serde_json::to_vec(&unchanged).expect("serialize");
        std::hint::black_box(&out);
        Sample::default().counter("payload_bytes", out.len() as u64)
    }));

    if let Some((ref repo_commits, ref repo_hint)) = repo_fixture {
        let repo_rows = LaneSolver::new(12).solve_with_mainline(repo_commits, repo_hint);
        let quality = measure_layout(&repo_rows);
        cases.push(Case::new("solve repo 5k", move || {
            let rows = LaneSolver::new(12).solve_with_mainline(repo_commits, repo_hint);
            std::hint::black_box(&rows);
            attach_layout_metrics(
                Sample::default().counter("rows", rows.len() as u64),
                quality,
            )
        }));
    }

    {
        let (ref mono_commits, ref mono_hint) = monorepo_fixture;
        let mono_rows = LaneSolver::new(12).solve_with_mainline(mono_commits, mono_hint);
        let quality = measure_layout(&mono_rows);
        cases.push(Case::new("solve monorepo 5k", move || {
            let rows = LaneSolver::new(12).solve_with_mainline(mono_commits, mono_hint);
            std::hint::black_box(&rows);
            attach_layout_metrics(
                Sample::default().counter("rows", rows.len() as u64),
                quality,
            )
        }));
    }

    {
        let first_quality = measure_layout(&first_window_rows);
        cases.push(Case::new("solve first_window 5k", move || {
            let rows = LaneSolver::new(12).solve(&first_window_commits);
            std::hint::black_box(&rows);
            attach_layout_metrics(
                Sample::default().counter("rows", rows.len() as u64),
                first_quality,
            )
        }));

        let inc_quality = measure_layout(&incremental_rows);
        cases.push(Case::new("solve incremental 10k", move || {
            let rows = LaneSolver::new(12).solve(&incremental_commits);
            std::hint::black_box(&rows);
            attach_layout_metrics(
                Sample::default()
                    .counter("rows", rows.len() as u64)
                    .metric("incremental_prefix_stability", incremental_stability),
                inc_quality,
            )
        }));
    }

    let rows = interleave(cases, opts.samples(7), opts.warmup(1));
    report.note(
        "synthetic 5k/30k/100k fixtures plus real-repo (this checkout) and monorepo-shaped 5k \
         histories; reports width, crossings, bends, stability, memory, and coloring conflicts"
            .to_string(),
    );
    report.extend(rows);
    report.finish();
}
