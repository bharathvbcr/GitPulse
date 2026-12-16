//! First-parent branch continuity, width, span, crossings, stability, and solve
//! time: baseline (first-come Pass 1) vs candidate (`solve_with_priority_tips`).
//!
//! Run with:
//!   `cargo bench --manifest-path src-tauri/Cargo.toml --bench lane_solver_continuity`
//!   (`-- --smoke` for 3 samples, `-- --json <path>` for the machine-readable report).

mod common;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet};
use std::path::PathBuf;

use std::time::Instant;

use common::fixture::trust_repo;
use common::{interleave, Case, Report, Sample};
use waylode_lib::commands::resolve_mainline_hint;
use waylode_lib::engine::git_reader::GitReader;
use waylode_lib::graph::{
    list_ref_decorations, mainline_chain_ids, LaneConnection, LaneSolver, MainlineHint,
    RawCommitNode, RefKind, RefScope, VisualCommitRow, MAINLINE_COLOR,
};

const PALETTE_SIZE: u32 = 12;
const GITPULSE_WINDOW: usize = 5_000;

struct ContinuityMetrics {
    fp_bends: u64,
    avoidable_fp_bends: u64,
    fragmented_named: u64,
    named_total: u64,
    crossings: u64,
    width: u64,
    fp_span: u64,
}

fn measure_metrics(
    commits: &[RawCommitNode],
    rows: &[VisualCommitRow],
    priority_tips: &[String],
) -> ContinuityMetrics {
    let n = rows.len();
    let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(n);
    for (i, c) in commits.iter().enumerate() {
        if !c.id.is_empty() {
            row_of.entry(c.id.as_str()).or_insert(i);
        }
    }

    let mut fp_children: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut fp_bends = 0u64;
    let mut fp_span = 0u64;
    let mut crossings = 0u64;

    for (i, row) in rows.iter().enumerate() {
        for (k, conn) in row.connections.iter().enumerate() {
            if conn.is_dangling {
                continue;
            }
            let target = i + conn.to_row_offset as usize;
            if target >= n {
                continue;
            }
            if k == 0 {
                fp_children[target].push(i);
                let delta = u64::from(conn.from_lane.abs_diff(conn.to_lane));
                fp_span += delta;
                if delta > 0 && !rows[target].is_mainline {
                    fp_bends += 1;
                }
            }
            if conn.from_lane != conn.to_lane {
                let lo = conn.from_lane.min(conn.to_lane);
                let hi = conn.from_lane.max(conn.to_lane);
                let cross_row = if conn.is_merge { i } else { target };
                for &lane in &rows[cross_row].active_lanes {
                    if lane > lo && lane < hi {
                        crossings += 1;
                    }
                }
            }
        }
    }

    // A non-mainline commit with `k == 0` children has a strictly avoidable
    // first-parent bend when NONE of its first-parent children shares its lane
    // (for example, when an earlier `k > 0` merge spawn stole the commit).
    let mut avoidable_fp_bends = 0u64;
    for (p, children) in fp_children.iter().enumerate() {
        if rows[p].is_mainline || children.is_empty() {
            continue;
        }
        let parent_lane = rows[p].lane;
        if !children.iter().any(|&c| rows[c].lane == parent_lane) {
            avoidable_fp_bends += 1;
        }
    }

    // Count distinct non-mainline named tips whose first-parent chain before
    // hitting mainline or root splits across more than one lane.
    let mut seen_tips: HashSet<usize> = HashSet::new();
    let mut named_total = 0u64;
    let mut fragmented_named = 0u64;
    for tip_id in priority_tips {
        let Some(&tip_row) = row_of.get(tip_id.as_str()) else {
            continue;
        };
        if rows[tip_row].is_mainline || !seen_tips.insert(tip_row) {
            continue;
        }
        named_total += 1;
        let tip_lane = rows[tip_row].lane;
        let mut cur = tip_row;
        let mut fragmented = false;
        while let Some(parent_id) = commits[cur].parent_ids.first() {
            if parent_id.is_empty() {
                break;
            }
            let Some(&next) = row_of.get(parent_id.as_str()) else {
                break;
            };
            if next <= cur || rows[next].is_mainline {
                break;
            }
            if rows[next].lane != tip_lane {
                fragmented = true;
                break;
            }
            cur = next;
        }
        if fragmented {
            fragmented_named += 1;
        }
    }

    let width = rows
        .iter()
        .flat_map(|r| {
            std::iter::once(r.lane)
                .chain(r.active_lanes.iter().copied())
                .chain(r.connections.iter().map(|c| c.to_lane))
        })
        .max()
        .map_or(0, |lane| u64::from(lane) + 1);

    ContinuityMetrics {
        fp_bends,
        avoidable_fp_bends,
        fragmented_named,
        named_total,
        crossings,
        width,
        fp_span,
    }
}

/// Counts how many rows changed lane between two solves of the same commits.
fn lane_delta(a: &[VisualCommitRow], b: &[VisualCommitRow]) -> u64 {
    a.iter()
        .zip(b.iter())
        .filter(|(x, y)| x.lane != y.lane)
        .count() as u64
}

/// Pre-change Pass 1 first-come baseline solver (Pass 0 reserves only mainline;
/// Pass 1 claims `pending` first-come for `k == 0` and `k > 0` merge spawns).
fn baseline_solve_first_come(
    commits: &[RawCommitNode],
    hint: &MainlineHint,
    palette_size: u32,
) -> Vec<VisualCommitRow> {
    struct Seg {
        alloc_from: usize,
        visual_from: usize,
        last_row: usize,
        close_target: Option<usize>,
        dangling_tail: bool,
        pinned: bool,
        column: u32,
        color: u32,
    }
    impl Seg {
        fn new(alloc_from: usize, visual_from: usize, last_row: usize) -> Self {
            Self {
                alloc_from,
                visual_from,
                last_row,
                close_target: None,
                dangling_tail: false,
                pinned: false,
                column: 0,
                color: 0,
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
    enum Spec {
        Dangling,
        Edge { segment: usize, target_row: usize },
    }

    let n = commits.len();
    if n == 0 {
        return Vec::new();
    }
    let window_end = n - 1;
    let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(n);
    for (idx, commit) in commits.iter().enumerate() {
        if !commit.id.is_empty() {
            row_of.entry(commit.id.as_str()).or_insert(idx);
        }
    }

    let mut segments: Vec<Seg> = Vec::new();
    let mut pending: HashMap<&str, usize> = HashMap::new();
    {
        let ids = mainline_chain_ids(commits, hint);
        let tip = row_of[ids[0].as_str()];
        let mut mainline = Seg::new(0, tip, tip);
        mainline.pinned = true;
        segments.push(mainline);
        for id in &ids {
            pending.insert(commits[row_of[id.as_str()]].id.as_str(), 0);
        }
    }

    let mut seg_of_row = vec![0usize; n];
    let mut conn_specs: Vec<Vec<Spec>> = Vec::with_capacity(n);

    for (i, commit) in commits.iter().enumerate() {
        let seg_id = match pending.remove(commit.id.as_str()) {
            Some(seg) => seg,
            None => {
                segments.push(Seg::new(i, i, i));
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
                specs.push(Spec::Dangling);
                continue;
            };
            if k == 0 {
                match pending.get(parent_id.as_str()) {
                    Some(&owner) if owner != seg_id => {
                        specs.push(Spec::Edge {
                            segment: owner,
                            target_row: parent_row,
                        });
                        let seg = &mut segments[seg_id];
                        seg.close_target =
                            Some(seg.close_target.map_or(parent_row, |e| e.max(parent_row)));
                    }
                    Some(_) => {
                        specs.push(Spec::Edge {
                            segment: seg_id,
                            target_row: parent_row,
                        });
                    }
                    None => {
                        pending.insert(parent_id.as_str(), seg_id);
                        specs.push(Spec::Edge {
                            segment: seg_id,
                            target_row: parent_row,
                        });
                    }
                }
                continues_below = true;
            } else if let Some(&owner) = pending.get(parent_id.as_str()) {
                specs.push(Spec::Edge {
                    segment: owner,
                    target_row: parent_row,
                });
            } else if !continues_below && seg_id != 0 {
                pending.insert(parent_id.as_str(), seg_id);
                specs.push(Spec::Edge {
                    segment: seg_id,
                    target_row: parent_row,
                });
                continues_below = true;
            } else {
                segments.push(Seg::new(i, i + 1, parent_row));
                let spawned = segments.len() - 1;
                pending.insert(parent_id.as_str(), spawned);
                specs.push(Spec::Edge {
                    segment: spawned,
                    target_row: parent_row,
                });
            }
        }
        conn_specs.push(specs);
    }

    for (i, specs) in conn_specs.iter().enumerate() {
        if specs.iter().any(|s| matches!(s, Spec::Dangling)) {
            let seg = &mut segments[seg_of_row[i]];
            if seg.last_row == i {
                seg.dangling_tail = true;
            }
        }
    }

    let mut width: u32 = 0;
    {
        let mut free: BTreeSet<u32> = BTreeSet::new();
        let mut busy: BinaryHeap<Reverse<(usize, u32)>> = BinaryHeap::new();
        for seg in segments.iter_mut() {
            let start = seg.alloc_from;
            while let Some(&Reverse((until, column))) = busy.peek() {
                if until < start {
                    busy.pop();
                    free.insert(column);
                } else {
                    break;
                }
            }
            let column = match free.iter().next().copied() {
                Some(c) => {
                    free.remove(&c);
                    c
                }
                None => {
                    width += 1;
                    width - 1
                }
            };
            seg.column = column;
            busy.push(Reverse((seg.alloc_until(window_end), column)));
        }
    }

    {
        const ADJACENT_REUSE_ROWS: usize = 2;
        let palette = palette_size as usize;
        let mut in_use = vec![0u32; palette];
        let mut expiry: BinaryHeap<Reverse<(usize, u32)>> = BinaryHeap::new();
        let mut cursor: usize = MAINLINE_COLOR as usize;
        let mut column_history: Vec<Option<(usize, u32)>> = vec![None; width as usize];
        for seg in segments.iter_mut() {
            let start = seg.alloc_from;
            while let Some(&Reverse((until, color))) = expiry.peek() {
                if until < start {
                    expiry.pop();
                    in_use[color as usize] = in_use[color as usize].saturating_sub(1);
                } else {
                    break;
                }
            }
            let avoid = column_history[seg.column as usize].and_then(|(until, color)| {
                (start <= until.saturating_add(ADJACENT_REUSE_ROWS)).then_some(color)
            });
            let mut chosen = (cursor % palette) as u32;
            let mut found = false;
            for step in 0..palette {
                let candidate = (cursor + step) % palette;
                if in_use[candidate] == 0 && avoid != Some(candidate as u32) {
                    chosen = candidate as u32;
                    found = true;
                    break;
                }
            }
            if !found {
                for step in 0..palette {
                    let candidate = (cursor + step) % palette;
                    if in_use[candidate] == 0 {
                        chosen = candidate as u32;
                        break;
                    }
                }
            }
            seg.color = chosen;
            cursor = (chosen as usize + 1) % palette;
            in_use[chosen as usize] += 1;
            let until = seg.alloc_until(window_end);
            expiry.push(Reverse((until, chosen)));
            column_history[seg.column as usize] = Some((until, chosen));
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
            active.insert(segments[s].column, segments[s].color);
        }
        let seg = &segments[seg_of_row[i]];
        let lane = seg.column;
        let color = seg.color;
        let mut active_lanes = Vec::with_capacity(active.len());
        let mut active_lane_colors = Vec::with_capacity(active.len());
        for (&column, &lane_color) in active.iter() {
            active_lanes.push(column);
            active_lane_colors.push(lane_color);
        }
        let connections = conn_specs[i]
            .iter()
            .enumerate()
            .map(|(k, spec)| match spec {
                Spec::Dangling => LaneConnection {
                    from_lane: lane,
                    to_lane: lane,
                    to_row_offset: 1,
                    is_merge: k > 0,
                    color_index: color,
                    is_dangling: true,
                },
                Spec::Edge {
                    segment,
                    target_row,
                } => LaneConnection {
                    from_lane: lane,
                    to_lane: segments[*segment].column,
                    to_row_offset: (target_row - i) as u32,
                    is_merge: k > 0,
                    color_index: if k == 0 {
                        color
                    } else {
                        segments[*segment].color
                    },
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
            is_mainline: seg_of_row[i] == 0,
        });
    }
    visual_rows
}

fn commit(id: String, parents: Vec<String>) -> RawCommitNode {
    RawCommitNode {
        summary: format!("commit {id}"),
        id,
        parent_ids: parents,
        timestamp: 0,
        author_name: "Bench".to_string(),
        author_email: "bench@example.com".to_string(),
    }
}

/// Synthetic tangled history: `branches` long-lived named branches, each
/// interleaved with earlier merges into mainline and short unnamed side forks
/// that would steal first-parent ownership under first-come Pass 1.
fn synthetic_tangled(
    branches: usize,
    depth: usize,
) -> (Vec<RawCommitNode>, MainlineHint, Vec<String>) {
    let mut commits = Vec::new();
    let mut priority_tips = Vec::new();

    for b in (0..branches).rev() {
        let m_merge = format!("m_merge_{b}");
        let m_base = if b == 0 {
            "root".to_string()
        } else {
            format!("m_merge_{}", b - 1)
        };
        let mid = format!("b{b}_c{}", depth / 2);
        // Mainline merge appears above the named branch in `--topo-order` and
        // merges an interior commit of the named branch.
        commits.push(commit(m_merge, vec![m_base.clone(), mid.clone()]));
        // A short unnamed fork also appears above the named branch and forks
        // off the same interior commit.
        commits.push(commit(format!("side_{b}"), vec![mid.clone()]));
        // The named branch itself.
        let tip_id = format!("b{b}_c{}", depth - 1);
        priority_tips.push(tip_id);
        for d in (0..depth).rev() {
            let parent = if d == 0 {
                m_base.clone()
            } else {
                format!("b{b}_c{}", d - 1)
            };
            commits.push(commit(format!("b{b}_c{d}"), vec![parent]));
        }
    }
    commits.push(commit("root".to_string(), vec![]));

    let hint = MainlineHint {
        branch_tips: vec![format!("m_merge_{}", branches - 1)],
        fallback_tip: None,
    };
    (commits, hint, priority_tips)
}

fn dump_branch_comparison(
    commits: &[RawCommitNode],
    hint: &MainlineHint,
    priority_tips: &[String],
    refs: &[waylode_lib::graph::RefDecoration],
    branch_name: &str,
    out_path: &str,
) {
    let tip_id = refs
        .iter()
        .find(|r| r.name == branch_name)
        .map(|r| r.commit_id.clone())
        .unwrap_or_else(|| panic!("branch {branch_name} not found in RefScope::Named"));

    let baseline = baseline_solve_first_come(commits, hint, PALETTE_SIZE);
    let candidate =
        LaneSolver::new(PALETTE_SIZE).solve_with_priority_tips(commits, hint, priority_tips);

    let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(commits.len());
    for (i, c) in commits.iter().enumerate() {
        row_of.entry(c.id.as_str()).or_insert(i);
    }

    // Walk the branch's first-parent chain until hitting mainline or root.
    let mut chain_rows = Vec::new();
    let mut cur = row_of[tip_id.as_str()];
    loop {
        chain_rows.push(cur);
        if baseline[cur].is_mainline {
            break;
        }
        let Some(p0) = commits[cur].parent_ids.first() else {
            break;
        };
        let Some(&next) = row_of.get(p0.as_str()) else {
            break;
        };
        if next <= cur {
            break;
        }
        cur = next;
    }

    let chain_set: HashSet<usize> = chain_rows.iter().copied().collect();
    // Collect any merge commits in the window that reference a commit on this chain as k > 0.
    let mut merge_refs = Vec::new();
    for (i, c) in commits.iter().enumerate() {
        for (k, pid) in c.parent_ids.iter().enumerate().skip(1) {
            if let Some(&target) = row_of.get(pid.as_str()) {
                if chain_set.contains(&target) && !baseline[target].is_mainline {
                    merge_refs.push(serde_json::json!({
                        "merge_row": i,
                        "merge_id": &c.id[..8.min(c.id.len())],
                        "summary": c.summary,
                        "parent_index": k,
                        "target_row": target,
                        "baseline_from_lane": baseline[i].lane,
                        "baseline_to_lane": baseline[target].lane,
                        "candidate_from_lane": candidate[i].lane,
                        "candidate_to_lane": candidate[target].lane,
                    }));
                }
            }
        }
    }

    let chain_entries: Vec<serde_json::Value> = chain_rows
        .iter()
        .map(|&r| {
            serde_json::json!({
                "row": r,
                "id": &commits[r].id[..8.min(commits[r].id.len())],
                "summary": commits[r].summary,
                "is_mainline": baseline[r].is_mainline,
                "baseline_lane": baseline[r].lane,
                "baseline_color": baseline[r].color_index,
                "candidate_lane": candidate[r].lane,
                "candidate_color": candidate[r].color_index,
            })
        })
        .collect();

    let base_metrics = measure_metrics(commits, &baseline, priority_tips);
    let cand_metrics = measure_metrics(commits, &candidate, priority_tips);

    let doc = serde_json::json!({
        "branch": branch_name,
        "tip_id": tip_id,
        "chain_len": chain_entries.len(),
        "chain": chain_entries,
        "merges_into_chain": merge_refs,
        "baseline_metrics": {
            "avoidable_fp_bends": base_metrics.avoidable_fp_bends,
            "fp_bends": base_metrics.fp_bends,
            "fragmented_named": base_metrics.fragmented_named,
            "named_total": base_metrics.named_total,
            "crossings": base_metrics.crossings,
            "width": base_metrics.width,
            "fp_span": base_metrics.fp_span,
        },
        "candidate_metrics": {
            "avoidable_fp_bends": cand_metrics.avoidable_fp_bends,
            "fp_bends": cand_metrics.fp_bends,
            "fragmented_named": cand_metrics.fragmented_named,
            "named_total": cand_metrics.named_total,
            "crossings": cand_metrics.crossings,
            "width": cand_metrics.width,
            "fp_span": cand_metrics.fp_span,
        },
    });
    std::fs::write(out_path, serde_json::to_string_pretty(&doc).unwrap())
        .expect("write branch dump json");
    eprintln!("wrote branch comparison for {branch_name} to {out_path}");
}

struct GitPulseFixture {
    commits: Vec<RawCommitNode>,
    hint: MainlineHint,
    priority_tips: Vec<String>,
    refs: Vec<waylode_lib::graph::RefDecoration>,
}

fn load_gitpulse_fixture() -> Option<GitPulseFixture> {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()?
        .to_path_buf();
    if !repo_root.join(".git").exists() {
        return None;
    }
    trust_repo(&repo_root);
    let repo_str = repo_root.to_str()?;
    let commits = GitReader::read_commit_history_paged(
        repo_str,
        0,
        GITPULSE_WINDOW,
        None,
        None,
        RefScope::Named,
    )
    .ok()?;
    if commits.is_empty() {
        return None;
    }
    let refs = list_ref_decorations(repo_str, RefScope::Named)
        .ok()?
        .decorations;
    let default_branch = GitReader::default_branch_name(repo_str).ok().flatten();
    let head_id = GitReader::head_id(repo_str).ok();
    let mainline = resolve_mainline_hint(&refs, default_branch.as_deref(), head_id.as_deref());
    let priority_tips: Vec<String> = refs
        .iter()
        .filter(|r| matches!(r.kind, RefKind::Local | RefKind::Remote))
        .map(|r| r.commit_id.clone())
        .collect();
    Some(GitPulseFixture {
        commits,
        hint: mainline.hint,
        priority_tips,
        refs,
    })
}

fn make_case<'a>(
    name: String,
    commits: &'a [RawCommitNode],
    hint: &'a MainlineHint,
    priority_tips: &'a [String],
    toggled_tips: &'a [String],
    use_candidate: bool,
) -> Case<'a> {
    Case::new(name, move || {
        let started = Instant::now();
        let rows = if use_candidate {
            LaneSolver::new(PALETTE_SIZE).solve_with_priority_tips(commits, hint, priority_tips)
        } else {
            baseline_solve_first_come(commits, hint, PALETTE_SIZE)
        };
        let elapsed = started.elapsed();
        let metrics = measure_metrics(commits, &rows, priority_tips);
        let toggled_rows = if use_candidate {
            LaneSolver::new(PALETTE_SIZE).solve_with_priority_tips(commits, hint, toggled_tips)
        } else {
            baseline_solve_first_come(commits, hint, PALETTE_SIZE)
        };
        let stability_delta = lane_delta(&rows, &toggled_rows);
        std::hint::black_box(&rows);
        Sample::default()
            .elapsed(elapsed)
            .counter("rows", rows.len() as u64)
            .counter("fp_bends", metrics.fp_bends)
            .counter("avoidable_fp_bends", metrics.avoidable_fp_bends)
            .counter("fragmented_named", metrics.fragmented_named)
            .counter("named_total", metrics.named_total)
            .counter("crossings", metrics.crossings)
            .counter("width", metrics.width)
            .counter("fp_span", metrics.fp_span)
            .counter("stability_delta", stability_delta)
    })
}

fn main() {
    let mut report = Report::new("lane_solver_continuity");

    let (syn_commits, syn_hint, syn_tips) = synthetic_tangled(60, 8);
    let mut syn_toggled = syn_tips.clone();
    if !syn_toggled.is_empty() {
        syn_toggled.pop();
    }

    let syn_cases = vec![
        make_case(
            "synthetic_tangled baseline".to_string(),
            &syn_commits,
            &syn_hint,
            &syn_tips,
            &syn_toggled,
            false,
        ),
        make_case(
            "synthetic_tangled candidate".to_string(),
            &syn_commits,
            &syn_hint,
            &syn_tips,
            &syn_toggled,
            true,
        ),
    ];
    let syn_rows = interleave(syn_cases, report.opts.samples(15), report.opts.warmup(2));
    report.extend(syn_rows);

    if let Some(GitPulseFixture {
        commits: gp_commits,
        hint: gp_hint,
        priority_tips: gp_tips,
        refs: gp_refs,
    }) = load_gitpulse_fixture()
    {
        let args: Vec<String> = std::env::args().collect();
        if let Some(pos) = args.iter().position(|a| a == "--dump-branch") {
            if let (Some(branch), Some(out_path)) = (args.get(pos + 1), args.get(pos + 2)) {
                dump_branch_comparison(&gp_commits, &gp_hint, &gp_tips, &gp_refs, branch, out_path);
                return;
            }
        }
        let mut gp_toggled = gp_tips.clone();
        if !gp_toggled.is_empty() {
            gp_toggled.pop();
        }
        let gp_cases = vec![
            make_case(
                "gitpulse_5k baseline".to_string(),
                &gp_commits,
                &gp_hint,
                &gp_tips,
                &gp_toggled,
                false,
            ),
            make_case(
                "gitpulse_5k candidate".to_string(),
                &gp_commits,
                &gp_hint,
                &gp_tips,
                &gp_toggled,
                true,
            ),
        ];
        let gp_rows = interleave(gp_cases, report.opts.samples(7), report.opts.warmup(1));
        report.extend(gp_rows);
        report.note(
            "gitpulse_5k reads the checkout's 5,000-commit RefScope::Named window; \
             stability_delta measures rows changing lane when one named tip ref is removed"
                .to_string(),
        );
    } else {
        report.note(
            "gitpulse_5k skipped (no .git directory at repository root); synthetic_tangled ran"
                .to_string(),
        );
    }

    report.finish();
}
