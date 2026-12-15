//! Layout quality and performance benchmark for `LaneSolver`.
//!
//! Compares three column-allocation strategies across real repository histories
//! (`GitPulse`, `DevCouncil`, `GitPulse-labs`, `Manvi` when present as sibling
//! checkouts) and a 100,000-commit synthetic merge-heavy fixture:
//!
//! * `baseline` — birth-order greedy first-fit column allocation (previous Pass 2).
//! * `shortest_span_first` — unconstrained shortest-span-first interval allocation.
//! * `span_weighted_barycenter` — production `LaneSolver::solve_with_mainline`.
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench lane_solver_layout`
//! (or with `--no-default-features` to skip GUI crates).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use waylode_lib::graph::{
    LaneConnection, LaneSolver, MainlineHint, RawCommitNode, VisualCommitRow, MAINLINE_COLUMN,
};
use waylode_lib::procguard::LockedSpawn;

const PALETTE_SIZE: u32 = 12;
const MAINLINE_SEGMENT: usize = 0;
const STABILITY_SHIFT: usize = 50;

#[derive(Clone, Copy, Debug)]
struct LayoutMetrics {
    crossings: u64,
    total_lanes: u32,
    mean_w: f64,
    peak_w: u32,
    hspan: u64,
    bends: u64,
    stability: f64,
    solver_time_ms: f64,
    output_kb: usize,
}

#[derive(Clone, Copy)]
enum RefMode {
    BaselineBirthOrder,
    ShortestSpanFirst,
}

struct RefSegment {
    alloc_from: usize,
    visual_from: usize,
    last_row: usize,
    close_target: Option<usize>,
    dangling_tail: bool,
    pinned: bool,
    column: u32,
}

impl RefSegment {
    fn new(alloc_from: usize, visual_from: usize, last_row: usize) -> Self {
        Self {
            alloc_from,
            visual_from,
            last_row,
            close_target: None,
            dangling_tail: false,
            pinned: false,
            column: 0,
        }
    }

    fn alloc_until(&self, window_end: usize) -> usize {
        if self.pinned {
            return window_end;
        }
        let mut until = self.last_row;
        if let Some(target) = self.close_target {
            until = until.max(target);
        }
        if self.dangling_tail {
            until = until.max(self.last_row.saturating_add(1));
        }
        until
    }
}

enum RefConnSpec {
    Dangling,
    Edge { segment: usize, target_row: usize },
}

fn ref_mainline_chain(
    commits: &[RawCommitNode],
    row_of: &HashMap<&str, usize>,
    hint: &MainlineHint,
) -> Vec<usize> {
    let tip = hint
        .branch_tips
        .iter()
        .chain(hint.fallback_tip.iter())
        .filter(|id| !id.is_empty())
        .find_map(|id| row_of.get(id.as_str()).copied())
        .unwrap_or(0);

    let mut chain = Vec::new();
    let mut cur = tip;
    loop {
        chain.push(cur);
        let next = commits[cur]
            .parent_ids
            .first()
            .filter(|id| !id.is_empty())
            .and_then(|id| row_of.get(id.as_str()).copied())
            .filter(|&r| r > cur);
        match next {
            Some(r) => cur = r,
            None => break,
        }
    }
    chain
}

struct IntervalSlot {
    min_start: usize,
    max_end: usize,
    intervals: BTreeMap<usize, usize>,
}

impl IntervalSlot {
    fn new(start: usize, end: usize) -> Self {
        let mut intervals = BTreeMap::new();
        intervals.insert(start, end);
        Self {
            min_start: start,
            max_end: end,
            intervals,
        }
    }

    fn is_free(&self, start: usize, end: usize) -> bool {
        if start > self.max_end || end < self.min_start {
            return true;
        }
        if self.intervals.len() == 1 {
            return false;
        }
        if let Some((_, &prev_end)) = self.intervals.range(..=start).next_back() {
            if prev_end >= start {
                return false;
            }
        }
        if let Some((&next_start, _)) = self.intervals.range(start..).next() {
            if next_start <= end {
                return false;
            }
        }
        true
    }

    fn insert(&mut self, start: usize, end: usize) {
        self.min_start = self.min_start.min(start);
        self.max_end = self.max_end.max(end);
        self.intervals.insert(start, end);
    }
}

/// Reference solver mirroring Pass 0, Pass 1, and Pass 3 of `LaneSolver`,
/// parameterized over the Pass 2 column allocator (`BaselineBirthOrder` or
/// `ShortestSpanFirst`).
fn solve_reference(
    commits: &[RawCommitNode],
    hint: &MainlineHint,
    mode: RefMode,
) -> Vec<VisualCommitRow> {
    let n = commits.len();
    if n == 0 {
        return Vec::new();
    }
    let window_end = n - 1;

    let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(n);
    for (i, c) in commits.iter().enumerate() {
        row_of.entry(c.id.as_str()).or_insert(i);
    }

    let mut segments: Vec<RefSegment> = Vec::new();
    let mut pending: HashMap<&str, usize> = HashMap::new();
    {
        let chain = ref_mainline_chain(commits, &row_of, hint);
        let tip = chain[0];
        let mut mainline = RefSegment::new(0, tip, tip);
        mainline.pinned = true;
        segments.push(mainline);
        for &row in &chain {
            pending.insert(commits[row].id.as_str(), MAINLINE_SEGMENT);
        }
    }

    let mut seg_of_row: Vec<usize> = vec![0; n];
    let mut conn_specs: Vec<Vec<RefConnSpec>> = Vec::with_capacity(n);

    for (i, commit) in commits.iter().enumerate() {
        let seg_id = match pending.remove(commit.id.as_str()) {
            Some(seg) => seg,
            None => {
                segments.push(RefSegment::new(i, i, i));
                segments.len() - 1
            }
        };
        seg_of_row[i] = seg_id;
        segments[seg_id].last_row = i;

        let mut continues_below = false;
        let mut specs = Vec::with_capacity(commit.parent_ids.len());
        for (k, parent_id) in commit.parent_ids.iter().enumerate() {
            let target_row = if parent_id.is_empty() {
                None
            } else {
                row_of.get(parent_id.as_str()).copied().filter(|&r| r > i)
            };
            let Some(parent_row) = target_row else {
                specs.push(RefConnSpec::Dangling);
                continue;
            };

            if k == 0 {
                match pending.get(parent_id.as_str()) {
                    Some(&owner) if owner != seg_id => {
                        specs.push(RefConnSpec::Edge {
                            segment: owner,
                            target_row: parent_row,
                        });
                        let seg = &mut segments[seg_id];
                        seg.close_target =
                            Some(seg.close_target.map_or(parent_row, |e| e.max(parent_row)));
                    }
                    Some(_) => {
                        specs.push(RefConnSpec::Edge {
                            segment: seg_id,
                            target_row: parent_row,
                        });
                    }
                    None => {
                        pending.insert(parent_id.as_str(), seg_id);
                        specs.push(RefConnSpec::Edge {
                            segment: seg_id,
                            target_row: parent_row,
                        });
                    }
                }
                continues_below = true;
            } else if let Some(&owner) = pending.get(parent_id.as_str()) {
                specs.push(RefConnSpec::Edge {
                    segment: owner,
                    target_row: parent_row,
                });
            } else if !continues_below && seg_id != MAINLINE_SEGMENT {
                pending.insert(parent_id.as_str(), seg_id);
                specs.push(RefConnSpec::Edge {
                    segment: seg_id,
                    target_row: parent_row,
                });
                continues_below = true;
            } else {
                segments.push(RefSegment::new(i, i + 1, parent_row));
                let spawned = segments.len() - 1;
                pending.insert(parent_id.as_str(), spawned);
                specs.push(RefConnSpec::Edge {
                    segment: spawned,
                    target_row: parent_row,
                });
            }
        }
        conn_specs.push(specs);
    }

    for (i, specs) in conn_specs.iter().enumerate() {
        if specs.iter().any(|s| matches!(s, RefConnSpec::Dangling)) {
            let seg = &mut segments[seg_of_row[i]];
            if seg.last_row == i {
                seg.dangling_tail = true;
            }
        }
    }

    match mode {
        RefMode::BaselineBirthOrder => {
            let mut active_cols: BinaryHeap<Reverse<(usize, u32)>> = BinaryHeap::new();
            let mut free_cols: BinaryHeap<Reverse<u32>> = BinaryHeap::new();
            let mut next_col: u32 = 0;

            for seg in &mut segments {
                let start = seg.alloc_from;
                while let Some(&Reverse((until, col))) = active_cols.peek() {
                    if until < start {
                        active_cols.pop();
                        free_cols.push(Reverse(col));
                    } else {
                        break;
                    }
                }
                let col = match free_cols.pop() {
                    Some(Reverse(c)) => c,
                    None => {
                        let c = next_col;
                        next_col += 1;
                        c
                    }
                };
                seg.column = col;
                active_cols.push(Reverse((seg.alloc_until(window_end), col)));
            }
        }
        RefMode::ShortestSpanFirst => {
            segments[MAINLINE_SEGMENT].column = MAINLINE_COLUMN;
            let mut order: Vec<usize> = (1..segments.len()).collect();
            order.sort_by_key(|&s| {
                let seg = &segments[s];
                let end = seg.alloc_until(window_end);
                let span = end.saturating_sub(seg.alloc_from);
                (span, seg.alloc_from, s)
            });
            let mut cols: Vec<IntervalSlot> = vec![IntervalSlot::new(0, window_end)];
            for s in order {
                let start = segments[s].alloc_from;
                let end = segments[s].alloc_until(window_end);
                let mut placed = None;
                for (c, slot) in cols.iter().enumerate().skip(1) {
                    if slot.is_free(start, end) {
                        placed = Some(c);
                        break;
                    }
                }
                let col = match placed {
                    Some(c) => {
                        cols[c].insert(start, end);
                        c
                    }
                    None => {
                        cols.push(IntervalSlot::new(start, end));
                        cols.len() - 1
                    }
                };
                segments[s].column = col as u32;
            }
        }
    }

    let mut starts_at: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
    let mut ends_before: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
    for (s, seg) in segments.iter().enumerate() {
        starts_at[seg.visual_from.min(n)].push(s);
        ends_before[(seg.last_row + 1).min(n)].push(s);
    }

    let mut active: BTreeMap<u32, u32> = BTreeMap::new();
    let mut visual_rows = Vec::with_capacity(n);
    for (i, commit) in commits.iter().enumerate() {
        for &s in &ends_before[i] {
            active.remove(&segments[s].column);
        }
        for &s in &starts_at[i] {
            active.insert(segments[s].column, segments[s].column % PALETTE_SIZE);
        }
        let seg = &segments[seg_of_row[i]];
        let lane = seg.column;
        let color = lane % PALETTE_SIZE;
        let active_lanes: Vec<u32> = active.keys().copied().collect();
        let active_lane_colors: Vec<u32> = active.values().copied().collect();
        let connections = conn_specs[i]
            .iter()
            .enumerate()
            .map(|(k, spec)| match spec {
                RefConnSpec::Dangling => LaneConnection {
                    from_lane: lane,
                    to_lane: lane,
                    to_row_offset: 1,
                    is_merge: k > 0,
                    color_index: color,
                    is_dangling: true,
                },
                RefConnSpec::Edge {
                    segment,
                    target_row,
                } => LaneConnection {
                    from_lane: lane,
                    to_lane: segments[*segment].column,
                    to_row_offset: (target_row - i) as u32,
                    is_merge: k > 0,
                    color_index: color,
                    is_dangling: false,
                },
            })
            .collect();

        visual_rows.push(VisualCommitRow {
            id: commit.id.clone(),
            parent_ids: commit.parent_ids.clone(),
            summary: commit.summary.clone(),
            author_name: commit.author_name.clone(),
            author_email: commit.author_email.clone(),
            timestamp: commit.timestamp,
            lane,
            color_index: color,
            active_lanes,
            active_lane_colors,
            connections,
            is_merge: commit.parent_ids.len() > 1,
            is_root: commit.parent_ids.is_empty(),
            is_mainline: seg_of_row[i] == MAINLINE_SEGMENT,
        });
    }

    visual_rows
}

fn measure_rows(rows: &[VisualCommitRow]) -> (u64, u32, f64, u32, u64, u64, usize) {
    let n = rows.len();
    if n == 0 {
        return (0, 0, 0.0, 0, 0, 0, 0);
    }
    let mut sum_w = 0u64;
    let mut peak_w = 0u32;
    let mut max_lane = 0u32;
    let mut hspan = 0u64;
    let mut bends = 0u64;
    let mut crossings = 0u64;
    let mut est_bytes = std::mem::size_of_val(rows);

    for (i, row) in rows.iter().enumerate() {
        let w = row.active_lanes.last().map_or(0, |&c| c + 1);
        sum_w += w as u64;
        peak_w = peak_w.max(w);
        max_lane = max_lane.max(row.lane);
        if let Some(&last) = row.active_lanes.last() {
            max_lane = max_lane.max(last);
        }
        est_bytes += std::mem::size_of_val(row.active_lanes.as_slice())
            + std::mem::size_of_val(row.active_lane_colors.as_slice())
            + std::mem::size_of_val(row.connections.as_slice());

        for conn in &row.connections {
            if conn.is_dangling || conn.from_lane == conn.to_lane {
                continue;
            }
            let lo = conn.from_lane.min(conn.to_lane);
            let hi = conn.from_lane.max(conn.to_lane);
            hspan += (hi - lo) as u64;
            bends += 1;

            // Horizontal crossing row: merge peels horizontally at row `i`,
            // first-parent closes horizontally at target row `i + offset`.
            let cross_row = if conn.is_merge {
                i
            } else {
                (i + conn.to_row_offset as usize).min(n - 1)
            };
            let lanes = &rows[cross_row].active_lanes;
            let start_idx = lanes.partition_point(|&c| c <= lo);
            let end_idx = lanes.partition_point(|&c| c < hi);
            crossings += (end_idx.saturating_sub(start_idx)) as u64;
        }
    }

    (
        crossings,
        max_lane + 1,
        sum_w as f64 / n as f64,
        peak_w,
        hspan,
        bends,
        est_bytes / 1024,
    )
}

fn measure_stability<F>(commits: &[RawCommitNode], base_rows: &[VisualCommitRow], solve: F) -> f64
where
    F: Fn(&[RawCommitNode], &MainlineHint) -> Vec<VisualCommitRow>,
{
    if commits.len() <= STABILITY_SHIFT + 10 {
        return 1.0;
    }
    let shifted = &commits[STABILITY_SHIFT..];
    let shifted_hint = MainlineHint {
        branch_tips: Vec::new(),
        fallback_tip: shifted.first().map(|c| c.id.clone()),
    };
    let shifted_rows = solve(shifted, &shifted_hint);
    let mut same = 0usize;
    let total = shifted_rows.len();
    for (idx, row) in shifted_rows.iter().enumerate() {
        if base_rows[idx + STABILITY_SHIFT].lane == row.lane {
            same += 1;
        }
    }
    same as f64 / total.max(1) as f64
}

fn benchmark_strategy<F>(
    commits: &[RawCommitNode],
    hint: &MainlineHint,
    runs: usize,
    compute_stability: bool,
    solve: F,
) -> LayoutMetrics
where
    F: Fn(&[RawCommitNode], &MainlineHint) -> Vec<VisualCommitRow>,
{
    let mut times_ms = Vec::with_capacity(runs);
    let mut last_rows = Vec::new();
    for _ in 0..runs {
        let t0 = Instant::now();
        last_rows = solve(commits, hint);
        times_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    times_ms.sort_by(|a, b| a.total_cmp(b));
    let median_ms = times_ms[times_ms.len() / 2];

    let (crossings, total_lanes, mean_w, peak_w, hspan, bends, output_kb) =
        measure_rows(&last_rows);
    let stability = if compute_stability {
        measure_stability(commits, &last_rows, solve)
    } else {
        f64::NAN
    };

    LayoutMetrics {
        crossings,
        total_lanes,
        mean_w,
        peak_w,
        hspan,
        bends,
        stability,
        solver_time_ms: median_ms,
        output_kb,
    }
}

fn load_git_repo(repo_path: &Path, limit: usize) -> Option<(Vec<RawCommitNode>, MainlineHint)> {
    if !repo_path.join(".git").exists() {
        return None;
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .args([
            "log",
            "--all",
            "--topo-order",
            &format!("-n{limit}"),
            "--format=%H%x1f%P%x1f%ct%x1f%s",
        ])
        .output_locked()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut commits = Vec::new();
    for line in text.lines() {
        let mut parts = line.split('\x1f');
        let id = parts.next()?.to_string();
        let parents_str = parts.next().unwrap_or("");
        let ts: i64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let summary = parts.next().unwrap_or("").to_string();
        let parent_ids: Vec<String> = parents_str
            .split_whitespace()
            .map(ToString::to_string)
            .collect();
        commits.push(RawCommitNode {
            id,
            parent_ids,
            timestamp: ts,
            author_name: String::new(),
            author_email: String::new(),
            summary,
        });
    }

    let head_id = Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .args(["rev-parse", "HEAD"])
        .output_locked()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());

    let mut branch_tips = Vec::new();
    for cand in ["refs/heads/main", "refs/heads/master"] {
        if let Ok(o) = Command::new("git")
            .arg("-C")
            .arg(repo_path)
            .args(["rev-parse", "--verify", cand])
            .output_locked()
        {
            if o.status.success() {
                let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                if !s.is_empty() {
                    branch_tips.push(s);
                }
            }
        }
    }

    Some((
        commits,
        MainlineHint {
            branch_tips,
            fallback_tip: head_id,
        },
    ))
}

fn synthetic_history(count: usize) -> (Vec<RawCommitNode>, MainlineHint) {
    // Generate a deterministic merge-heavy 100k-commit DAG with a mainline,
    // frequent short feature branches (2-3 commits), and periodic octopus
    // merges so column allocation and the width guardrail are exercised at
    // scale.
    let mut commits = Vec::with_capacity(count);
    let mut next = count;
    let mut block = 0usize;
    while next > 0 && commits.len() < count {
        if next > 12 && block % 3 == 0 {
            let has_octo = block % 6 == 0 && next > 16;
            let main_parent = if has_octo { next - 6 } else { next - 4 };
            let mut parents = vec![format!("c{main_parent}"), format!("c{}", next - 1)];
            if has_octo {
                parents.push(format!("c{}", next - 4));
            }
            commits.push(RawCommitNode {
                id: format!("c{next}"),
                parent_ids: parents,
                timestamp: 1_700_000_000 + next as i64,
                author_name: "Synth".to_string(),
                author_email: "synth@example.com".to_string(),
                summary: format!("merge {next}"),
            });
            commits.push(RawCommitNode {
                id: format!("c{}", next - 1),
                parent_ids: vec![format!("c{}", next - 2)],
                timestamp: 1_700_000_000 + (next - 1) as i64,
                author_name: "Synth".to_string(),
                author_email: "synth@example.com".to_string(),
                summary: format!("feat a1 {}", next - 1),
            });
            commits.push(RawCommitNode {
                id: format!("c{}", next - 2),
                parent_ids: vec![format!("c{}", next - 3)],
                timestamp: 1_700_000_000 + (next - 2) as i64,
                author_name: "Synth".to_string(),
                author_email: "synth@example.com".to_string(),
                summary: format!("feat a2 {}", next - 2),
            });
            commits.push(RawCommitNode {
                id: format!("c{}", next - 3),
                parent_ids: vec![format!("c{main_parent}")],
                timestamp: 1_700_000_000 + (next - 3) as i64,
                author_name: "Synth".to_string(),
                author_email: "synth@example.com".to_string(),
                summary: format!("feat a3 {}", next - 3),
            });
            if has_octo {
                commits.push(RawCommitNode {
                    id: format!("c{}", next - 4),
                    parent_ids: vec![format!("c{}", next - 5)],
                    timestamp: 1_700_000_000 + (next - 4) as i64,
                    author_name: "Synth".to_string(),
                    author_email: "synth@example.com".to_string(),
                    summary: format!("feat b1 {}", next - 4),
                });
                commits.push(RawCommitNode {
                    id: format!("c{}", next - 5),
                    parent_ids: vec![format!("c{main_parent}")],
                    timestamp: 1_700_000_000 + (next - 5) as i64,
                    author_name: "Synth".to_string(),
                    author_email: "synth@example.com".to_string(),
                    summary: format!("feat b2 {}", next - 5),
                });
                next -= 6;
            } else {
                next -= 4;
            }
        } else {
            let parents = if next > 1 {
                vec![format!("c{}", next - 1)]
            } else {
                Vec::new()
            };
            commits.push(RawCommitNode {
                id: format!("c{next}"),
                parent_ids: parents,
                timestamp: 1_700_000_000 + next as i64,
                author_name: "Synth".to_string(),
                author_email: "synth@example.com".to_string(),
                summary: format!("main {next}"),
            });
            next -= 1;
        }
        block += 1;
    }
    commits.truncate(count);
    let tip = commits.first().map(|c| c.id.clone());
    let hint = MainlineHint {
        branch_tips: tip.clone().into_iter().collect(),
        fallback_tip: tip,
    };
    (commits, hint)
}

fn find_repo_dir(name: &str) -> Option<PathBuf> {
    if let Ok(root) = std::env::var("LANE_BENCH_ROOT") {
        let p = PathBuf::from(root).join(name);
        if p.join(".git").exists() {
            return Some(p);
        }
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo_root) = manifest_dir.parent() {
        if name == "GitPulse" && repo_root.join(".git").exists() {
            return Some(repo_root.to_path_buf());
        }
        if let Some(workspace_root) = repo_root.parent() {
            let sibling = workspace_root.join(name);
            if sibling.join(".git").exists() {
                return Some(sibling);
            }
        }
    }
    let app_path = PathBuf::from("/app").join(name);
    if app_path.join(".git").exists() {
        return Some(app_path);
    }
    None
}

fn pct_delta(cur: f64, base: f64) -> String {
    if base.abs() < f64::EPSILON {
        return "  +0.0%".to_string();
    }
    let pct = (cur - base) / base * 100.0;
    format!("{pct:+6.1}%")
}

fn print_row(label: &str, m: LayoutMetrics, base: Option<LayoutMetrics>) {
    let cross_d = base
        .map(|b| pct_delta(m.crossings as f64, b.crossings as f64))
        .unwrap_or_else(|| "   base".to_string());
    let mean_d = base
        .map(|b| pct_delta(m.mean_w, b.mean_w))
        .unwrap_or_else(|| "   base".to_string());
    let peak_d = base
        .map(|b| pct_delta(m.peak_w as f64, b.peak_w as f64))
        .unwrap_or_else(|| "   base".to_string());
    let time_ratio = base
        .map(|b| format!("{:5.2}x", m.solver_time_ms / b.solver_time_ms.max(0.001)))
        .unwrap_or_else(|| " 1.00x".to_string());
    let stab = if m.stability.is_nan() {
        "   n/a".to_string()
    } else {
        format!("{:5.1}%", m.stability * 100.0)
    };
    println!(
        "  {label:<25} | cross={:>7} ({cross_d}) | lanes={:>4} | mean_w={:>6.2} ({mean_d}) | peak_w={:>4} ({peak_d}) | hspan={:>7} | bends={:>6} | stab={stab} | time={:>7.2}ms ({time_ratio}) | out={:>6}KiB",
        m.crossings, m.total_lanes, m.mean_w, m.peak_w, m.hspan, m.bends, m.solver_time_ms, m.output_kb
    );
}

fn run_fixture(
    name: &str,
    commits: &[RawCommitNode],
    hint: &MainlineHint,
    runs: usize,
    compute_stability: bool,
) {
    println!("\n=== {name} ({} commits) ===", commits.len());
    let base = benchmark_strategy(commits, hint, runs, compute_stability, |c, h| {
        solve_reference(c, h, RefMode::BaselineBirthOrder)
    });
    let ssf = benchmark_strategy(commits, hint, runs, compute_stability, |c, h| {
        solve_reference(c, h, RefMode::ShortestSpanFirst)
    });
    let bary = benchmark_strategy(commits, hint, runs, compute_stability, |c, h| {
        LaneSolver::new(PALETTE_SIZE).solve_with_mainline(c, h)
    });
    print_row("baseline", base, None);
    print_row("shortest_span_first", ssf, Some(base));
    print_row("span_weighted_barycenter", bary, Some(base));
}

fn main() {
    let repos = [
        ("GitPulse", 5_000usize),
        ("DevCouncil", 5_000),
        ("GitPulse-labs", 5_000),
        ("Manvi", 2_851),
    ];

    for (name, limit) in repos {
        match find_repo_dir(name).and_then(|p| load_git_repo(&p, limit)) {
            Some((commits, hint)) => {
                run_fixture(name, &commits, &hint, 3, true);
            }
            None => {
                println!("\n=== {name} (skipped: repository not found locally) ===");
            }
        }
    }

    let (synth_commits, synth_hint) = synthetic_history(100_000);
    run_fixture("synthetic_100k", &synth_commits, &synth_hint, 1, false);
}
