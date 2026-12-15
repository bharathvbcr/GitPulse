//! Lane placement benchmark: baseline (`MainlineHint` without `head_tip` or
//! `tip_priorities`) vs. HEAD-pinned + priority-ordered solver across:
//!
//! 1. This repository (`GitPulse` history + refs)
//! 2. A synthetic tangled monorepo (2,000 commits, 40 branches)
//! 3. A 100k-commit many-branch fixture (100,000 commits, 110+ refs)
//!
//! Run with:
//!   `cargo bench --manifest-path src-tauri/Cargo.toml --bench lane_solver_placement -- --smoke`
//! Optional:
//!   `--svg /tmp/lane_placement_before_after.svg` writes a side-by-side visual
//!   comparison on a tangled history.

mod common;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Instant;

use common::{interleave, Case, Report, Sample};
use waylode_lib::engine::git_cli::git_text;
use waylode_lib::engine::git_reader::GitReader;
use waylode_lib::graph::{
    list_ref_decorations, LaneSolver, MainlineHint, RawCommitNode, RefDecoration, RefKind,
    RefPriority, RefScope, VisualCommitRow,
};

struct Fixture {
    name: &'static str,
    commits: Vec<RawCommitNode>,
    baseline_hint: MainlineHint,
    new_hint: MainlineHint,
    local_tip_ids: Vec<String>,
    head_tip_id: Option<String>,
}

struct LayoutMetrics {
    head_lane: Option<u32>,
    mean_local_lane: f64,
    edge_crossings: u64,
    total_lane_width: u64,
    max_lane_width: u32,
    total_edge_length: u64,
    edge_bends: u64,
    estimated_bytes: u64,
}

fn build_tip_priorities(refs: &[RefDecoration]) -> BTreeMap<String, RefPriority> {
    let mut map = BTreeMap::new();
    for r in refs {
        if r.commit_id.is_empty() {
            continue;
        }
        let prio = match r.kind {
            RefKind::Head | RefKind::Local => RefPriority::Local,
            RefKind::Remote => RefPriority::Remote,
            RefKind::Tag => RefPriority::Tag,
            RefKind::Other => RefPriority::Other,
        };
        map.entry(r.commit_id.clone())
            .and_modify(|existing: &mut RefPriority| {
                if prio < *existing {
                    *existing = prio;
                }
            })
            .or_insert(prio);
    }
    map
}

fn load_this_repo_fixture() -> Option<Fixture> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent()?;
    if !repo_root.join(".git").exists() {
        return None;
    }
    let repo_str = repo_root.to_str()?;
    common::fixture::trust_repo(repo_root);
    let commits = GitReader::read_commit_history(repo_str, 2_000, None).ok()?;
    if commits.is_empty() {
        return None;
    }
    let refs = list_ref_decorations(repo_str, RefScope::Named)
        .ok()
        .map(|l| l.decorations)
        .unwrap_or_default();
    let head_id = git_text(repo_root, &["rev-parse", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| refs.iter().find(|r| r.is_head).map(|r| r.commit_id.clone()));

    let mut branch_tips = Vec::new();
    for name in ["main", "master", "trunk", "develop"] {
        for r in &refs {
            if r.kind == RefKind::Local && r.name == name {
                branch_tips.push(r.commit_id.clone());
            }
        }
        for r in &refs {
            if r.kind == RefKind::Remote && r.name.ends_with(&format!("/{name}")) {
                branch_tips.push(r.commit_id.clone());
            }
        }
        if !branch_tips.is_empty() {
            break;
        }
    }
    let tip_priorities = build_tip_priorities(&refs);
    let local_tip_ids: Vec<String> = refs
        .iter()
        .filter(|r| r.kind == RefKind::Local)
        .map(|r| r.commit_id.clone())
        .collect();

    let baseline_hint = MainlineHint {
        branch_tips: branch_tips.clone(),
        fallback_tip: head_id.clone(),
        head_tip: None,
        tip_priorities: BTreeMap::new(),
    };
    let new_hint = MainlineHint {
        branch_tips,
        fallback_tip: head_id.clone(),
        head_tip: head_id.clone(),
        tip_priorities,
    };

    Some(Fixture {
        name: "this_repo",
        commits,
        baseline_hint,
        new_hint,
        local_tip_ids,
        head_tip_id: head_id,
    })
}

/// Deterministic synthetic generator for a tangled monorepo or 100k many-branch
/// repository in topological order (newest first).
fn generate_tangled_fixture(
    name: &'static str,
    total_commits: usize,
    local_branches: usize,
    remote_branches: usize,
    tags: usize,
    seed: u64,
) -> Fixture {
    let mut state = seed ^ 0x517C_C1B7_2722_0A95;
    let mut next = || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        state >> 32
    };

    // Build chronological commits (oldest index 0 .. newest index total_commits-1),
    // then reverse into topological newest-first order.
    let mut parents_chrono: Vec<Vec<usize>> = Vec::with_capacity(total_commits);
    let mut timestamps_chrono: Vec<i64> = Vec::with_capacity(total_commits);

    let num_active_tips = 1 + 1 + local_branches + remote_branches; // trunk + head + locals + remotes
    let mut tip_of: Vec<usize> = vec![0; num_active_tips];

    // Root commit (index 0) on trunk.
    parents_chrono.push(Vec::new());
    timestamps_chrono.push(1_700_000_000);

    for idx in 1..total_commits {
        let roll = next() % 100;
        let branch_slot = if roll < 32 {
            0 // trunk
        } else if roll < 42 {
            1 // feature HEAD
        } else if roll < 68 {
            2 + (next() as usize % local_branches.max(1))
        } else {
            2 + local_branches + (next() as usize % remote_branches.max(1))
        };

        let first_parent = tip_of[branch_slot];
        let mut ps = vec![first_parent];

        // Periodic merges into trunk or between branches.
        if branch_slot == 0 && idx > 10 && next() % 7 == 0 {
            let merged_slot = 2 + (next() as usize % (local_branches + remote_branches).max(1));
            let merged = tip_of[merged_slot];
            if merged != first_parent {
                ps.push(merged);
            }
        } else if branch_slot > 1 && idx > 20 && next() % 15 == 0 {
            // Merge trunk into feature branch.
            let trunk = tip_of[0];
            if trunk != first_parent {
                ps.push(trunk);
            }
        }

        // Occasionally fork a fresh branch off trunk.
        if branch_slot > 1 && next() % 40 == 0 {
            ps[0] = tip_of[0];
        }

        parents_chrono.push(ps);
        // Remote branches occasionally get slightly newer timestamps so baseline
        // row order puts them ahead of HEAD and local branches.
        let bonus = if branch_slot >= 2 + local_branches {
            500
        } else {
            0
        };
        timestamps_chrono.push(1_700_000_000 + (idx as i64) * 60 + bonus);
        tip_of[branch_slot] = idx;
    }

    // Reverse into newest-first topological order.
    let mut commits: Vec<RawCommitNode> = Vec::with_capacity(total_commits);
    for chrono_idx in (0..total_commits).rev() {
        let id = format!("c{chrono_idx:06}");
        let parent_ids = parents_chrono[chrono_idx]
            .iter()
            .map(|&p| format!("c{p:06}"))
            .collect();
        commits.push(RawCommitNode {
            id,
            parent_ids,
            timestamp: timestamps_chrono[chrono_idx],
            author_name: "Bench".to_string(),
            author_email: "bench@example.com".to_string(),
            summary: format!("Commit {chrono_idx}"),
        });
    }

    let trunk_tip = format!("c{:06}", tip_of[0]);
    let head_tip = format!("c{:06}", tip_of[1]);

    let mut tip_priorities = BTreeMap::new();
    tip_priorities.insert(trunk_tip.clone(), RefPriority::Local);
    tip_priorities.insert(head_tip.clone(), RefPriority::Local);

    let mut local_tip_ids = vec![trunk_tip.clone(), head_tip.clone()];
    for &tip in tip_of.iter().skip(2).take(local_branches) {
        let id = format!("c{tip:06}");
        local_tip_ids.push(id.clone());
        tip_priorities
            .entry(id)
            .and_modify(|p| {
                if RefPriority::Local < *p {
                    *p = RefPriority::Local;
                }
            })
            .or_insert(RefPriority::Local);
    }
    for &tip in tip_of.iter().take(num_active_tips).skip(2 + local_branches) {
        let id = format!("c{tip:06}");
        tip_priorities.entry(id).or_insert(RefPriority::Remote);
    }
    for t in 0..tags {
        let target = ((t + 1) * total_commits) / (tags + 2);
        let id = format!("c{target:06}");
        tip_priorities.entry(id).or_insert(RefPriority::Tag);
    }

    let baseline_hint = MainlineHint {
        branch_tips: vec![trunk_tip.clone()],
        fallback_tip: Some(head_tip.clone()),
        head_tip: None,
        tip_priorities: BTreeMap::new(),
    };
    let new_hint = MainlineHint {
        branch_tips: vec![trunk_tip],
        fallback_tip: Some(head_tip.clone()),
        head_tip: Some(head_tip.clone()),
        tip_priorities,
    };

    Fixture {
        name,
        commits,
        baseline_hint,
        new_hint,
        local_tip_ids,
        head_tip_id: Some(head_tip),
    }
}

fn compute_metrics(
    rows: &[VisualCommitRow],
    head_tip_id: Option<&str>,
    local_tip_ids: &[String],
) -> LayoutMetrics {
    let mut lane_by_id: HashMap<&str, u32> = HashMap::with_capacity(rows.len());
    let mut total_lane_width: u64 = 0;
    let mut max_lane_width: u32 = 0;
    let mut total_edge_length: u64 = 0;
    let mut edge_bends: u64 = 0;
    let mut estimated_bytes: u64 = std::mem::size_of_val(rows) as u64;

    for row in rows {
        lane_by_id.insert(row.id.as_str(), row.lane);
        let row_max = row
            .active_lanes
            .iter()
            .copied()
            .chain(std::iter::once(row.lane))
            .max()
            .unwrap_or(0)
            + 1;
        total_lane_width += row_max as u64;
        max_lane_width = max_lane_width.max(row_max);

        estimated_bytes += (row.active_lanes.capacity() * 4
            + row.active_lane_colors.capacity() * 4
            + row.connections.capacity()
                * std::mem::size_of::<waylode_lib::graph::LaneConnection>())
            as u64;

        for conn in &row.connections {
            if conn.is_dangling {
                continue;
            }
            let dx = conn.from_lane.abs_diff(conn.to_lane);
            total_edge_length += conn.to_row_offset as u64 + dx as u64;
            if dx > 0 {
                edge_bends += 1;
            }
        }
    }

    let head_lane = head_tip_id.and_then(|id| lane_by_id.get(id).copied());
    let mut local_sum: u64 = 0;
    let mut local_count: u64 = 0;
    for id in local_tip_ids {
        if let Some(&lane) = lane_by_id.get(id.as_str()) {
            local_sum += lane as u64;
            local_count += 1;
        }
    }
    let mean_local_lane = if local_count > 0 {
        local_sum as f64 / local_count as f64
    } else {
        0.0
    };

    // Count edge crossings over the first 2,000 rows (keeps 100k fixture fast
    // while accurately measuring the visible graph window).
    let crossing_window = rows.len().min(2_000);
    let mut edges: Vec<(usize, usize, u32, u32)> = Vec::new();
    for (r, row) in rows.iter().enumerate().take(crossing_window) {
        for conn in &row.connections {
            if conn.is_dangling {
                continue;
            }
            let target = r + conn.to_row_offset as usize;
            if target < crossing_window && conn.from_lane != conn.to_lane {
                edges.push((r, target, conn.from_lane, conn.to_lane));
            }
        }
    }
    let mut edge_crossings: u64 = 0;
    for i in 0..edges.len() {
        let (r1, t1, x1, y1) = edges[i];
        let min_x1 = x1.min(y1);
        let max_x1 = x1.max(y1);
        for &(r2, t2, x2, y2) in &edges[(i + 1)..] {
            if r2 >= t1 {
                break;
            }
            if t2 <= r1 {
                continue;
            }
            // Horizontal segments at bend rows or diagonal overlap check.
            let min_x2 = x2.min(y2);
            let max_x2 = x2.max(y2);
            if min_x1 < max_x2 && min_x2 < max_x1 {
                // Opposite orientation in (row, lane) space indicates a crossing.
                let o1 = (x1 as i64 - x2 as i64) * (y1 as i64 - y2 as i64);
                if o1 < 0 {
                    edge_crossings += 1;
                }
            }
        }
    }

    LayoutMetrics {
        head_lane,
        mean_local_lane,
        edge_crossings,
        total_lane_width,
        max_lane_width,
        total_edge_length,
        edge_bends,
        estimated_bytes,
    }
}

/// Measures layout stability: how many existing commits change lane when
/// (a) a new commit is prepended on HEAD, and (b) a remote ref is added.
fn stability_nodes_moved(fixture: &Fixture, use_new: bool) -> (u64, u64) {
    let sample_n = fixture.commits.len().min(1_000);
    let base_commits = &fixture.commits[..sample_n];
    let base_hint = if use_new {
        fixture.new_hint.clone()
    } else {
        fixture.baseline_hint.clone()
    };
    let base_rows = LaneSolver::new(12).solve_with_mainline(base_commits, &base_hint);
    let base_lanes: HashMap<&str, u32> =
        base_rows.iter().map(|r| (r.id.as_str(), r.lane)).collect();

    // (a) Prepend a new commit on HEAD.
    let head_parent = fixture
        .head_tip_id
        .clone()
        .unwrap_or_else(|| base_commits[0].id.clone());
    let new_commit = RawCommitNode {
        id: "new_head_commit".to_string(),
        parent_ids: vec![head_parent],
        timestamp: base_commits[0].timestamp + 60,
        author_name: "Bench".to_string(),
        author_email: "bench@example.com".to_string(),
        summary: "New HEAD commit".to_string(),
    };
    let mut after_commit = Vec::with_capacity(base_commits.len() + 1);
    after_commit.push(new_commit);
    after_commit.extend_from_slice(base_commits);
    let mut after_commit_hint = base_hint.clone();
    if use_new {
        after_commit_hint.head_tip = Some("new_head_commit".to_string());
        after_commit_hint
            .tip_priorities
            .insert("new_head_commit".to_string(), RefPriority::Local);
    }
    let after_rows = LaneSolver::new(12).solve_with_mainline(&after_commit, &after_commit_hint);
    let moved_on_commit = after_rows
        .iter()
        .filter(|r| {
            base_lanes
                .get(r.id.as_str())
                .is_some_and(|&old_lane| old_lane != r.lane)
        })
        .count() as u64;

    // (b) Add a new remote ref on an interior commit.
    let mut after_ref_hint = base_hint;
    if use_new && base_commits.len() > 10 {
        after_ref_hint
            .tip_priorities
            .entry(base_commits[10].id.clone())
            .or_insert(RefPriority::Remote);
    }
    let after_ref_rows = LaneSolver::new(12).solve_with_mainline(base_commits, &after_ref_hint);
    let moved_on_ref = after_ref_rows
        .iter()
        .filter(|r| {
            base_lanes
                .get(r.id.as_str())
                .is_some_and(|&old_lane| old_lane != r.lane)
        })
        .count() as u64;

    (moved_on_commit, moved_on_ref)
}

#[cfg(target_os = "linux")]
fn current_rss_kb() -> u64 {
    std::fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok())
        .map_or(0, |pages| pages * 4)
}

#[cfg(not(target_os = "linux"))]
fn current_rss_kb() -> u64 {
    0
}

fn write_before_after_svg(path: &Path) {
    let fixture = generate_tangled_fixture("visual_tangled", 28, 3, 4, 2, 42);
    let before = LaneSolver::new(12).solve_with_mainline(&fixture.commits, &fixture.baseline_hint);
    let after = LaneSolver::new(12).solve_with_mainline(&fixture.commits, &fixture.new_hint);

    let palette = [
        "#3b82f6", "#22c55e", "#f59e0b", "#ec4899", "#a855f7", "#06b6d4", "#ef4444", "#84cc16",
        "#f97316", "#14b8a6", "#6366f1", "#eab308",
    ];
    let row_h = 24.0_f64;
    let lane_w = 22.0_f64;
    let panel_w = 460.0_f64;
    let height = 70.0 + (fixture.commits.len() as f64) * row_h + 20.0;
    let width = panel_w * 2.0 + 40.0;

    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\">\n\
         <rect width=\"100%\" height=\"100%\" fill=\"#0f172a\"/>\n\
         <style>text {{ font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 11px; fill: #e2e8f0; }} .title {{ font-size: 14px; font-weight: bold; fill: #f8fafc; }} .badge {{ font-size: 10px; font-weight: bold; }}</style>\n"
    );

    let panels = [
        ("Before (Baseline: alloc_from order)", &before, 20.0_f64),
        (
            "After (HEAD col 1 + Local > Remote priority)",
            &after,
            panel_w + 20.0,
        ),
    ];

    let trunk_id = fixture
        .new_hint
        .branch_tips
        .first()
        .cloned()
        .unwrap_or_default();
    let head_id = fixture.head_tip_id.clone().unwrap_or_default();

    for (title, rows, x_off) in panels {
        svg.push_str(&format!(
            "<text class=\"title\" x=\"{}\" y=\"28\">{title}</text>\n",
            x_off + 8.0
        ));
        let top_y = 54.0;
        let graph_x = x_off + 24.0;

        // Draw edges first.
        for (i, r) in rows.iter().enumerate() {
            let x1 = graph_x + (r.lane as f64) * lane_w;
            let y1 = top_y + (i as f64) * row_h;
            for conn in &r.connections {
                if conn.is_dangling {
                    continue;
                }
                let x2 = graph_x + (conn.to_lane as f64) * lane_w;
                let y2 = top_y + ((i + conn.to_row_offset as usize) as f64) * row_h;
                let color = palette[(conn.color_index as usize) % palette.len()];
                if (x1 - x2).abs() < 0.1 {
                    svg.push_str(&format!(
                        "<line x1=\"{x1}\" y1=\"{y1}\" x2=\"{x2}\" y2=\"{y2}\" stroke=\"{color}\" stroke-width=\"2.2\" stroke-opacity=\"0.85\"/>\n"
                    ));
                } else {
                    let mid_y = (y1 + y2) * 0.5;
                    svg.push_str(&format!(
                        "<path d=\"M {x1} {y1} C {x1} {mid_y}, {x2} {mid_y}, {x2} {y2}\" fill=\"none\" stroke=\"{color}\" stroke-width=\"2.2\" stroke-opacity=\"0.85\"/>\n"
                    ));
                }
            }
        }

        // Draw nodes and labels.
        let max_lane = rows.iter().map(|r| r.lane).max().unwrap_or(0);
        let label_x = graph_x + ((max_lane + 2) as f64) * lane_w;
        for (i, r) in rows.iter().enumerate() {
            let cx = graph_x + (r.lane as f64) * lane_w;
            let cy = top_y + (i as f64) * row_h;
            let color = palette[(r.color_index as usize) % palette.len()];
            let radius = if r.id == head_id || r.id == trunk_id {
                5.5
            } else {
                4.0
            };
            svg.push_str(&format!(
                "<circle cx=\"{cx}\" cy=\"{cy}\" r=\"{radius}\" fill=\"{color}\" stroke=\"#0f172a\" stroke-width=\"1.5\"/>\n"
            ));
            let tag = if r.id == trunk_id {
                " [TRUNK main]"
            } else if r.id == head_id {
                " [HEAD feature]"
            } else if let Some(&p) = fixture.new_hint.tip_priorities.get(&r.id) {
                match p {
                    RefPriority::Local => " [local]",
                    RefPriority::Remote => " [remote]",
                    RefPriority::Tag => " [tag]",
                    RefPriority::Other => " [other]",
                    RefPriority::Unlabeled => "",
                }
            } else {
                ""
            };
            svg.push_str(&format!(
                "<text x=\"{label_x}\" y=\"{}\">{} (L{}){}</text>\n",
                cy + 4.0,
                r.id,
                r.lane,
                tag
            ));
        }
    }

    svg.push_str("</svg>\n");
    std::fs::write(path, svg).expect("write SVG comparison");
}

fn main() {
    let mut svg_out: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--svg" {
            svg_out = args.next().map(PathBuf::from);
        }
    }
    if let Some(path) = svg_out {
        write_before_after_svg(&path);
        eprintln!("Wrote before/after SVG to {}", path.display());
    }

    let mut report = Report::new("lane_solver_placement");
    let rounds = report.opts.samples(7);
    let warmup = report.opts.warmup(2);

    let mut fixtures = Vec::new();
    if let Some(repo_fix) = load_this_repo_fixture() {
        fixtures.push(repo_fix);
    }
    fixtures.push(generate_tangled_fixture(
        "tangled_monorepo",
        2_000,
        12,
        18,
        6,
        0xCAFE_BABE,
    ));
    fixtures.push(generate_tangled_fixture(
        "scale_100k",
        100_000,
        30,
        60,
        20,
        0xDEAD_BEEF,
    ));

    let mut cases: Vec<Case<'_>> = Vec::new();
    for fixture in &fixtures {
        let first_window_n = fixture.commits.len().min(500);
        for (variant, use_new) in [("baseline", false), ("new", true)] {
            let case_name = format!("{}/{variant}", fixture.name);
            let (moved_commit, moved_ref) = stability_nodes_moved(fixture, use_new);
            let hint = if use_new {
                &fixture.new_hint
            } else {
                &fixture.baseline_hint
            };

            cases.push(Case::new(case_name, move || {
                let t_first = Instant::now();
                let first_rows = LaneSolver::new(12)
                    .solve_with_mainline(&fixture.commits[..first_window_n], hint);
                let first_window_ms = t_first.elapsed().as_secs_f64() * 1_000.0;
                std::hint::black_box(&first_rows);

                let t_full = Instant::now();
                let rows = LaneSolver::new(12).solve_with_mainline(&fixture.commits, hint);
                let elapsed = t_full.elapsed();

                let m = compute_metrics(
                    &rows,
                    fixture.head_tip_id.as_deref(),
                    &fixture.local_tip_ids,
                );
                let rss_kb = current_rss_kb();

                let mut sample = Sample::default()
                    .elapsed(elapsed)
                    .counter("rows", rows.len() as u64)
                    .counter("head_lane", m.head_lane.map_or(u64::MAX, u64::from))
                    .counter("edge_crossings", m.edge_crossings)
                    .counter("total_lane_width", m.total_lane_width)
                    .counter("max_lane_width", m.max_lane_width as u64)
                    .counter("total_edge_length", m.total_edge_length)
                    .counter("edge_bends", m.edge_bends)
                    .counter("stability_moved_commit", moved_commit)
                    .counter("stability_moved_ref", moved_ref)
                    .metric("mean_local_lane", m.mean_local_lane)
                    .metric("first_window_ms", first_window_ms)
                    .metric("update_ms", elapsed.as_secs_f64() * 1_000.0)
                    .metric("row_mem_kb", m.estimated_bytes as f64 / 1024.0)
                    .metric("rss_kb", rss_kb as f64);
                sample
                    .counters
                    .insert("first_window_rows", first_window_n as u64);
                sample
            }));
        }
    }

    let rows = interleave(cases, rounds, warmup);
    for row in rows {
        report.push(row);
    }
    report.finish();
}
