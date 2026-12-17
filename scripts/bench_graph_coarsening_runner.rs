//! Reproducible benchmark runner for topological supernode coarsening vs flat
//! `LaneSolver` across GitPulse, Manvi, and DevCouncil.
//!
//! Invoked by `scripts/bench-graph-coarsening.mjs`. Reads real Git histories
//! (`git log --topo-order` + `git for-each-ref`), runs `n` interleaved trials
//! of flat baseline (twice per round to measure the empirical noise floor) and
//! `coarsen_graph + LaneSolver`, verifies 100% GrouseFlocks ancestry
//! conservation (collapsed and partially expanded), and emits JSON to stdout.

#[path = "."]
pub mod graph {
    #[path = "../src-tauri/src/graph/lane_solver.rs"]
    pub mod lane_solver;
    #[path = "../src-tauri/src/graph/coarsen.rs"]
    pub mod coarsen;

    pub use lane_solver::{
        mainline_chain_ids, LaneConnection, LaneSolver, MainlineHint, RawCommitNode,
        VisualCommitRow, MAINLINE_COLOR, MAINLINE_COLUMN, UNKNOWN_PARENT,
    };

    #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum RefKind {
        Local,
        Remote,
        Tag,
        Head,
        Other,
    }

    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
    pub struct RefDecoration {
        pub name: String,
        pub kind: RefKind,
        pub commit_id: String,
        pub is_head: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub remote: Option<String>,
    }
}

use graph::coarsen::{
    coarsen_graph, verify_ancestry_conservation, CoarsenOptions, SupernodeKind,
};
use graph::{LaneSolver, MainlineHint, RawCommitNode, RefDecoration, RefKind, VisualCommitRow};
use serde::Serialize;
use std::collections::HashSet;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

const MAX_GRAPH_CONTENT_WIDTH: f64 = 4096.0;
const SPACIOUS_ORIGIN_X: f64 = 20.0;
const SPACIOUS_LANE_WIDTH: f64 = 30.0;
const SPACIOUS_NODE_RADIUS: f64 = 5.0;
const COMPACT_ORIGIN_X: f64 = 14.0;
const COMPACT_LANE_WIDTH: f64 = 18.0;
const COMPACT_NODE_RADIUS: f64 = 3.5;

#[derive(Debug, Serialize)]
struct CaseReport {
    repo: String,
    scope: String,
    window_limit: usize,
    trials: usize,
    raw_rows: usize,
    coarsened_rows: usize,
    row_reduction_pct: f64,
    csm_supernodes: usize,
    linear_supernodes: usize,
    flat_peak_lanes: u32,
    coarsened_peak_lanes: u32,
    lane_reduction_pct: f64,
    flat_width_spacious_px: f64,
    coarsened_width_spacious_px: f64,
    flat_width_compact_px: f64,
    coarsened_width_compact_px: f64,
    flat_clips_4096_spacious: bool,
    coarsened_clips_4096_spacious: bool,
    coarsened_clips_4096_compact: bool,
    flat_median_ms: f64,
    flat_iqr_ms: f64,
    coarsen_only_median_ms: f64,
    coarsen_only_iqr_ms: f64,
    coarsened_total_median_ms: f64,
    coarsened_total_iqr_ms: f64,
    delta_median_ms: f64,
    delta_iqr_ms: f64,
    noise_floor_median_ms: f64,
    noise_floor_iqr_ms: f64,
    ancestry_conserved_collapsed: bool,
    ancestry_conserved_partial_expand: bool,
    ancestry_error: Option<String>,
}

fn load_commits(repo: &Path, scope: &str, limit: usize) -> Vec<RawCommitNode> {
    let mut args = vec![
        "log",
        "--topo-order",
        "--format=format:%H%x01%P%x01%ct%x01%s%x01%an%x01%ae%x00",
    ];
    let limit_arg = format!("-n{limit}");
    args.push(&limit_arg);
    if scope == "all" {
        args.push("--all");
    } else {
        args.push("HEAD");
    }
    let output = Command::new("git")
        .current_dir(repo)
        .args(&args)
        .output()
        .expect("git log failed");
    assert!(
        output.status.success(),
        "git log failed for {}: {}",
        repo.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    let raw = String::from_utf8_lossy(&output.stdout);
    let mut commits = Vec::new();
    for record in raw.split('\0') {
        let trimmed = record.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split('\x01');
        let id = parts.next().unwrap_or("").trim().to_string();
        if id.is_empty() {
            continue;
        }
        let parents_str = parts.next().unwrap_or("");
        let parent_ids: Vec<String> = parents_str
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let timestamp: i64 = parts.next().unwrap_or("0").trim().parse().unwrap_or(0);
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
    commits
}

fn load_refs(repo: &Path, scope: &str) -> (Vec<RefDecoration>, Option<String>) {
    let head_out = Command::new("git")
        .current_dir(repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .expect("git rev-parse HEAD");
    let head_id = if head_out.status.success() {
        Some(String::from_utf8_lossy(&head_out.stdout).trim().to_string())
    } else {
        None
    };

    if scope == "head" {
        let mut refs = Vec::new();
        if let Some(ref hid) = head_id {
            refs.push(RefDecoration {
                name: "HEAD".to_string(),
                kind: RefKind::Head,
                commit_id: hid.clone(),
                is_head: true,
                remote: None,
            });
        }
        return (refs, head_id);
    }

    let out = Command::new("git")
        .current_dir(repo)
        .args([
            "for-each-ref",
            "--format=%(refname)%09%(refname:short)%09%(*objectname)%09%(objectname)",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ])
        .output()
        .expect("git for-each-ref");
    let mut refs = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 4 {
            continue;
        }
        let full = cols[0];
        let short = cols[1];
        let peeled = if !cols[2].is_empty() { cols[2] } else { cols[3] };
        let kind = if full.starts_with("refs/heads/") {
            RefKind::Local
        } else if full.starts_with("refs/remotes/") {
            RefKind::Remote
        } else if full.starts_with("refs/tags/") {
            RefKind::Tag
        } else {
            RefKind::Other
        };
        let is_head = head_id.as_deref() == Some(peeled) && kind == RefKind::Local && short == "main";
        refs.push(RefDecoration {
            name: short.to_string(),
            kind,
            commit_id: peeled.to_string(),
            is_head,
            remote: None,
        });
    }
    (refs, head_id)
}

fn max_occupied_lane(rows: &[VisualCommitRow]) -> u32 {
    let mut max_lane = 0u32;
    for r in rows {
        max_lane = max_lane.max(r.lane);
        for &l in &r.active_lanes {
            max_lane = max_lane.max(l);
        }
        for c in &r.connections {
            max_lane = max_lane.max(c.from_lane).max(c.to_lane);
        }
    }
    max_lane
}

fn measure_width_px(max_lane: u32, origin_x: f64, lane_width: f64, node_radius: f64) -> f64 {
    origin_x + (max_lane as f64) * lane_width + node_radius + origin_x
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = p * (sorted.len() - 1) as f64;
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    if lo == hi {
        sorted[lo]
    } else {
        sorted[lo] + (sorted[hi] - sorted[lo]) * (idx - lo as f64)
    }
}

fn median_and_iqr(mut vals: Vec<f64>) -> (f64, f64) {
    vals.sort_by(|a, b| a.total_cmp(b));
    let med = percentile(&vals, 0.5);
    let q1 = percentile(&vals, 0.25);
    let q3 = percentile(&vals, 0.75);
    (med, q3 - q1)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let trials: usize = args
        .iter()
        .position(|a| a == "--trials")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(15);
    let window_limit: usize = args
        .iter()
        .position(|a| a == "--window")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(5_000);

    let mut repos: Vec<(String, String)> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--repo" && i + 2 < args.len() {
            repos.push((args[i + 1].clone(), args[i + 2].clone()));
            i += 3;
        } else {
            i += 1;
        }
    }
    if repos.is_empty() {
        repos = vec![
            ("GitPulse".to_string(), "/app/GitPulse".to_string()),
            ("Manvi".to_string(), "/app/Manvi".to_string()),
            ("DevCouncil".to_string(), "/app/DevCouncil".to_string()),
        ];
    }

    let mut reports: Vec<CaseReport> = Vec::new();

    for (name, repo_path) in &repos {
        for scope in ["head", "all"] {
            let path = Path::new(repo_path);
            let raw = load_commits(path, scope, window_limit);
            let (refs, head_id) = load_refs(path, scope);
            let main_tips: Vec<String> = refs
                .iter()
                .filter(|r| r.kind == RefKind::Local && (r.name == "main" || r.name == "master"))
                .map(|r| r.commit_id.clone())
                .collect();
            let hint = MainlineHint {
                branch_tips: main_tips,
                fallback_tip: head_id.clone(),
            };
            let opts = CoarsenOptions::default();

            // Warmup (2 rounds)
            for _ in 0..2 {
                let _ = LaneSolver::new(12).solve_with_mainline(&raw, &hint);
                let c = coarsen_graph(&raw, &refs, &hint, &opts);
                let _ = LaneSolver::new(12).solve_with_mainline(&c.commits, &hint);
            }

            let mut flat_times = Vec::with_capacity(trials);
            let mut coarsen_only_times = Vec::with_capacity(trials);
            let mut coarsened_total_times = Vec::with_capacity(trials);
            let mut deltas = Vec::with_capacity(trials);
            let mut noise_deltas = Vec::with_capacity(trials);

            let mut flat_rows_out = Vec::new();
            let mut coarsened_rows_out = Vec::new();
            let mut last_coarsened = None;

            for _ in 0..trials {
                let t0 = Instant::now();
                let flat_a = LaneSolver::new(12).solve_with_mainline(&raw, &hint);
                let flat_a_ms = t0.elapsed().as_secs_f64() * 1000.0;

                let t1 = Instant::now();
                let coarsened = coarsen_graph(&raw, &refs, &hint, &opts);
                let coarsen_ms = t1.elapsed().as_secs_f64() * 1000.0;
                let coarse_visual = LaneSolver::new(12).solve_with_mainline(&coarsened.commits, &hint);
                let total_ms = t1.elapsed().as_secs_f64() * 1000.0;

                let t2 = Instant::now();
                let _flat_b = LaneSolver::new(12).solve_with_mainline(&raw, &hint);
                let flat_b_ms = t2.elapsed().as_secs_f64() * 1000.0;

                flat_times.push(flat_a_ms);
                coarsen_only_times.push(coarsen_ms);
                coarsened_total_times.push(total_ms);
                deltas.push(total_ms - flat_a_ms);
                noise_deltas.push((flat_b_ms - flat_a_ms).abs());

                flat_rows_out = flat_a;
                coarsened_rows_out = coarse_visual;
                last_coarsened = Some(coarsened);
            }

            let coarsened = last_coarsened.expect("trials >= 1");
            let csm_supernodes = coarsened
                .supernodes
                .iter()
                .filter(|s| s.kind == SupernodeKind::SquashMergeBubble)
                .count();
            let linear_supernodes = coarsened
                .supernodes
                .iter()
                .filter(|s| s.kind == SupernodeKind::LinearChain)
                .count();

            // Verify 100% ancestry conservation on full collapsed and partial expand (10% expanded).
            let collapsed_res = verify_ancestry_conservation(&raw, &coarsened, &refs);
            let mut partial_opts = CoarsenOptions::default();
            let mut expanded = HashSet::new();
            for (idx, s) in coarsened.supernodes.iter().enumerate() {
                if idx % 10 == 0 {
                    expanded.insert(s.id.clone());
                }
            }
            partial_opts.expanded_supernodes = expanded;
            let partial = coarsen_graph(&raw, &refs, &hint, &partial_opts);
            let partial_res = verify_ancestry_conservation(&raw, &partial, &refs);

            let ancestry_error = collapsed_res
                .as_ref()
                .err()
                .cloned()
                .or_else(|| partial_res.as_ref().err().cloned());

            let raw_rows = raw.len();
            let coarsened_rows = coarsened.commits.len();
            let row_reduction_pct = if raw_rows > 0 {
                (1.0 - (coarsened_rows as f64 / raw_rows as f64)) * 100.0
            } else {
                0.0
            };

            let flat_max_lane = max_occupied_lane(&flat_rows_out);
            let coarse_max_lane = max_occupied_lane(&coarsened_rows_out);
            let flat_peak_lanes = flat_max_lane + 1;
            let coarsened_peak_lanes = coarse_max_lane + 1;
            let lane_reduction_pct = if flat_peak_lanes > 0 {
                (1.0 - (coarsened_peak_lanes as f64 / flat_peak_lanes as f64)) * 100.0
            } else {
                0.0
            };

            let flat_width_spacious_px = measure_width_px(
                flat_max_lane,
                SPACIOUS_ORIGIN_X,
                SPACIOUS_LANE_WIDTH,
                SPACIOUS_NODE_RADIUS,
            );
            let coarsened_width_spacious_px = measure_width_px(
                coarse_max_lane,
                SPACIOUS_ORIGIN_X,
                SPACIOUS_LANE_WIDTH,
                SPACIOUS_NODE_RADIUS,
            );
            let flat_width_compact_px = measure_width_px(
                flat_max_lane,
                COMPACT_ORIGIN_X,
                COMPACT_LANE_WIDTH,
                COMPACT_NODE_RADIUS,
            );
            let coarsened_width_compact_px = measure_width_px(
                coarse_max_lane,
                COMPACT_ORIGIN_X,
                COMPACT_LANE_WIDTH,
                COMPACT_NODE_RADIUS,
            );

            let (flat_median_ms, flat_iqr_ms) = median_and_iqr(flat_times);
            let (coarsen_only_median_ms, coarsen_only_iqr_ms) = median_and_iqr(coarsen_only_times);
            let (coarsened_total_median_ms, coarsened_total_iqr_ms) =
                median_and_iqr(coarsened_total_times);
            let (delta_median_ms, delta_iqr_ms) = median_and_iqr(deltas);
            let (noise_floor_median_ms, noise_floor_iqr_ms) = median_and_iqr(noise_deltas);

            reports.push(CaseReport {
                repo: name.clone(),
                scope: scope.to_string(),
                window_limit,
                trials,
                raw_rows,
                coarsened_rows,
                row_reduction_pct,
                csm_supernodes,
                linear_supernodes,
                flat_peak_lanes,
                coarsened_peak_lanes,
                lane_reduction_pct,
                flat_width_spacious_px,
                coarsened_width_spacious_px,
                flat_width_compact_px,
                coarsened_width_compact_px,
                flat_clips_4096_spacious: flat_width_spacious_px > MAX_GRAPH_CONTENT_WIDTH,
                coarsened_clips_4096_spacious: coarsened_width_spacious_px
                    > MAX_GRAPH_CONTENT_WIDTH,
                coarsened_clips_4096_compact: coarsened_width_compact_px > MAX_GRAPH_CONTENT_WIDTH,
                flat_median_ms,
                flat_iqr_ms,
                coarsen_only_median_ms,
                coarsen_only_iqr_ms,
                coarsened_total_median_ms,
                coarsened_total_iqr_ms,
                delta_median_ms,
                delta_iqr_ms,
                noise_floor_median_ms,
                noise_floor_iqr_ms,
                ancestry_conserved_collapsed: collapsed_res.is_ok(),
                ancestry_conserved_partial_expand: partial_res.is_ok(),
                ancestry_error,
            });
        }
    }

    println!(
        "{}",
        serde_json::to_string_pretty(&reports).expect("serialize benchmark report")
    );
}
