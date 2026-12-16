//! Benchmark comparing push-down `git log` filters (`ec25ad7464` baseline)
//! against bounded in-memory non-path filter evaluation + `simplify_history_reporting`.
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --no-default-features --bench graph_filter_window -- --smoke`
//!
//! Measures across:
//! 1. `GitPulse` real repository (`grep:graph`, `grep:fix`, `no-merges`, `first-parent`)
//! 2. Synthetic large multi-branch history (4,000 commits, frequent merges)
//! 3. 9-commit clock-skew fixture (`since:2026-06-01` recall: 3/8 baseline vs 8/8 in-memory)
//!
//! Reports: dangling edges, edge crossings, total lanes, mean & max lane width,
//! edge length & bends, layout-stability score, time to first window,
//! incremental update time, and peak RSS memory.

mod common;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use common::fixture::{git, trust_repo};
use common::{interleave, Case, Report, Sample};
use waylode_lib::analyzer::{compute_first_parent_set, CommitFilter};
use waylode_lib::engine::git_reader::{GitReader, HistoryWalkFilter};
use waylode_lib::graph::{
    bounded_scan_limit, list_ref_decorations, mainline_chain_ids, simplify_history_reporting,
    LaneSolver, MainlineHint, RawCommitNode, RefDecoration, RefScope, VisualCommitRow,
};
use waylode_lib::procguard::LockedSpawn;

#[derive(Debug, Default, Clone)]
struct LayoutMetrics {
    rows: usize,
    total_edges: usize,
    dangling_edges: usize,
    crossings: usize,
    total_lanes: usize,
    mean_lane_width_x100: u64,
    max_lane_width: usize,
    total_edge_length: usize,
    bends: usize,
}

impl LayoutMetrics {
    fn from_rows(rows: &[VisualCommitRow]) -> Self {
        let mut m = Self {
            rows: rows.len(),
            ..Default::default()
        };
        let mut max_lane = 0usize;
        let mut width_sum = 0usize;
        // Collect non-dangling edges as (r_from, r_to, l_from, l_to) for crossing count.
        let mut edges: Vec<(usize, usize, u32, u32)> = Vec::new();

        for (r_idx, row) in rows.iter().enumerate() {
            max_lane = max_lane.max(row.lane as usize);
            for &l in &row.active_lanes {
                max_lane = max_lane.max(l as usize);
            }
            let w = row.active_lanes.len();
            width_sum += w;
            m.max_lane_width = m.max_lane_width.max(w);

            for conn in &row.connections {
                m.total_edges += 1;
                if conn.is_dangling {
                    m.dangling_edges += 1;
                } else {
                    let r_to = r_idx + conn.to_row_offset as usize;
                    let dx = conn.from_lane.abs_diff(conn.to_lane) as usize;
                    m.total_edge_length += conn.to_row_offset as usize + dx;
                    if conn.from_lane != conn.to_lane {
                        m.bends += 1;
                    }
                    edges.push((r_idx, r_to, conn.from_lane, conn.to_lane));
                }
            }
        }
        m.total_lanes = if rows.is_empty() { 0 } else { max_lane + 1 };
        m.mean_lane_width_x100 = if rows.is_empty() {
            0
        } else {
            ((width_sum as u64) * 100) / (rows.len() as u64)
        };

        // Count pairwise crossings between vertically overlapping edges.
        // For edges e1=(a1..b1, l1->t1) and e2=(a2..b2, l2->t2) with overlapping
        // row spans (max(a1,a2) < min(b1,b2)), a crossing occurs when their
        // lane ordering inverts between top and bottom endpoints.
        for i in 0..edges.len() {
            let (a1, b1, l1, t1) = edges[i];
            for &(a2, b2, l2, t2) in &edges[i + 1..] {
                if a2 >= b1 {
                    break;
                }
                if a1.max(a2) < b1.min(b2) {
                    let cmp_top = l1.cmp(&l2);
                    let cmp_bot = t1.cmp(&t2);
                    if cmp_top != std::cmp::Ordering::Equal
                        && cmp_bot != std::cmp::Ordering::Equal
                        && cmp_top != cmp_bot
                    {
                        m.crossings += 1;
                    }
                }
            }
        }
        m
    }

    fn dangling_bps(&self) -> u64 {
        if self.total_edges == 0 {
            0
        } else {
            ((self.dangling_edges as u64) * 10_000) / (self.total_edges as u64)
        }
    }
}

/// Fraction (in basis points 0..=10000) of shared commits that keep the exact
/// same lane between two solved windows.
fn layout_stability_bps(prev: &[VisualCommitRow], next: &[VisualCommitRow]) -> u64 {
    let prev_lanes: HashMap<&str, u32> = prev.iter().map(|r| (r.id.as_str(), r.lane)).collect();
    let mut shared = 0u64;
    let mut stable = 0u64;
    for row in next {
        if let Some(&old_lane) = prev_lanes.get(row.id.as_str()) {
            shared += 1;
            if old_lane == row.lane {
                stable += 1;
            }
        }
    }
    if shared == 0 {
        10_000
    } else {
        (stable * 10_000) / shared
    }
}

/// Reads peak RSS in KiB on Linux (`/proc/self/status` `VmHWM`), or 0 elsewhere.
fn peak_rss_kib() -> u64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmHWM:") {
                    if let Some(kb) = rest.split_whitespace().next().and_then(|s| s.parse().ok()) {
                        return kb;
                    }
                }
            }
        }
        0
    }
    #[cfg(not(target_os = "linux"))]
    {
        0
    }
}

/// Evaluates our bounded in-memory pipeline on a pre-fetched or live repo window.
fn solve_in_memory(
    raw: &[RawCommitNode],
    bodies: Option<&[String]>,
    filter: &CommitFilter,
    max_commits: usize,
    refs: &[RefDecoration],
    head_id: Option<&str>,
) -> Vec<VisualCommitRow> {
    let main_tips: Vec<String> = refs
        .iter()
        .filter(|r| r.name == "main")
        .map(|r| r.commit_id.clone())
        .collect();
    let mut hint = MainlineHint {
        branch_tips: main_tips,
        fallback_tip: head_id.map(str::to_string),
    };
    let fp_set = filter.first_parent.then(|| {
        let mut tips: Vec<&str> = refs.iter().map(|r| r.commit_id.as_str()).collect();
        if let Some(h) = head_id {
            tips.push(h);
        }
        compute_first_parent_set(raw, &tips)
    });
    let keep: Vec<bool> = raw
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let body = bodies.and_then(|b| b.get(i)).map(String::as_str);
            filter.matches_commit_with_context(c, body, fp_set.as_ref())
        })
        .collect();
    let chain = mainline_chain_ids(raw, &hint);
    let mut survivors = simplify_history_reporting(raw, &keep).commits;
    survivors.truncate(max_commits);
    let kept: HashSet<&str> = survivors.iter().map(|c| c.id.as_str()).collect();
    let survivor = chain.iter().find(|id| kept.contains(id.as_str())).cloned();
    hint = MainlineHint {
        branch_tips: survivor.into_iter().collect(),
        fallback_tip: None,
    };
    LaneSolver::new(12).solve_with_mainline(&survivors, &hint)
}

/// Simulates the `ec25ad7464` push-down baseline (drops non-matching commits
/// without parent rewriting before `LaneSolver`).
fn solve_pushdown_baseline(
    raw: &[RawCommitNode],
    bodies: Option<&[String]>,
    filter: &CommitFilter,
    max_commits: usize,
    refs: &[RefDecoration],
    head_id: Option<&str>,
) -> Vec<VisualCommitRow> {
    let fp_set = filter.first_parent.then(|| {
        let mut tips: Vec<&str> = refs.iter().map(|r| r.commit_id.as_str()).collect();
        if let Some(h) = head_id {
            tips.push(h);
        }
        compute_first_parent_set(raw, &tips)
    });
    let dropped_only: Vec<RawCommitNode> = raw
        .iter()
        .enumerate()
        .filter(|(i, c)| {
            let body = bodies.and_then(|b| b.get(*i)).map(String::as_str);
            filter.matches_commit_with_context(c, body, fp_set.as_ref())
        })
        .map(|(_, c)| c.clone())
        .take(max_commits)
        .collect();
    LaneSolver::new(12).solve(&dropped_only)
}

/// Generates a synthetic multi-branch DAG (newest first) with merges every 6th
/// commit and varied subjects/bodies for `grep:` and `no-merges` / `first-parent`.
fn synthetic_multi_branch(count: usize) -> Vec<RawCommitNode> {
    let mut commits = Vec::with_capacity(count);
    let mut next = count;
    while next > 0 && commits.len() < count {
        if next > 5 && next.is_multiple_of(6) {
            commits.push(RawCommitNode {
                id: format!("{next:040x}"),
                parent_ids: vec![format!("{:040x}", next - 4), format!("{:040x}", next - 1)],
                timestamp: 1_780_000_000 + next as i64 * 60,
                author_name: "Ada".into(),
                author_email: "ada@example.com".into(),
                summary: format!("Merge branch feature-{next}"),
            });
            commits.push(RawCommitNode {
                id: format!("{:040x}", next - 1),
                parent_ids: vec![format!("{:040x}", next - 2)],
                timestamp: 1_780_000_000 + (next - 1) as i64 * 60,
                author_name: "Bob".into(),
                author_email: "bob@example.com".into(),
                summary: format!("fix(graph): side branch fix {}", next - 1),
            });
            commits.push(RawCommitNode {
                id: format!("{:040x}", next - 2),
                parent_ids: vec![format!("{:040x}", next - 3)],
                timestamp: 1_780_000_000 + (next - 2) as i64 * 60,
                author_name: "Bob".into(),
                author_email: "bob@example.com".into(),
                summary: format!("chore: side work {}", next - 2),
            });
            commits.push(RawCommitNode {
                id: format!("{:040x}", next - 3),
                parent_ids: vec![format!("{:040x}", next - 4)],
                timestamp: 1_780_000_000 + (next - 3) as i64 * 60,
                author_name: "Ada".into(),
                author_email: "ada@example.com".into(),
                summary: format!("feat: branch start {}", next - 3),
            });
            next -= 4;
        } else {
            let parents = if next > 1 {
                vec![format!("{:040x}", next - 1)]
            } else {
                Vec::new()
            };
            commits.push(RawCommitNode {
                id: format!("{next:040x}"),
                parent_ids: parents,
                timestamp: 1_780_000_000 + next as i64 * 60,
                author_name: "Ada".into(),
                author_email: "ada@example.com".into(),
                summary: if next.is_multiple_of(5) {
                    format!("fix(graph): mainline update {next}")
                } else {
                    format!("chore: mainline tick {next}")
                },
            });
            next -= 1;
        }
    }
    commits.truncate(count);
    commits
}

/// Builds the 9-commit clock-skew fixture in a temporary git repository.
fn build_clock_skew_fixture(root: &Path) -> PathBuf {
    let dir = root.join("clock-skew");
    std::fs::create_dir_all(&dir).expect("mkdir clock-skew");
    git(&dir, &["init", "-q", "-b", "main"]);
    trust_repo(&dir);

    let commit_at = |msg: &str, epoch: i64| {
        std::fs::write(dir.join("f.txt"), format!("{msg}\n")).expect("write");
        git(&dir, &["add", "f.txt"]);
        let ts = format!("{epoch} +0000");
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=Bench",
                "-c",
                "user.email=bench@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                msg,
            ])
            .env("GIT_AUTHOR_DATE", &ts)
            .env("GIT_COMMITTER_DATE", &ts)
            .current_dir(&dir)
            .output_locked()
            .expect("git commit");
        assert!(out.status.success());
    };

    let june_02 = 1_780_358_400;
    let skew_2025 = 1_735_689_600;
    let june_10 = 1_781_049_600;
    for i in 0..5 {
        commit_at(&format!("early june {i}"), june_02 + i * 86_400);
    }
    commit_at("skewed 2025", skew_2025);
    for i in 0..3 {
        commit_at(&format!("late june {i}"), june_10 + i * 86_400);
    }
    dir
}

fn record_metrics(sample: Sample, m: &LayoutMetrics, stability_bps: u64) -> Sample {
    sample
        .counter("rows", m.rows as u64)
        .counter("dangling_edges", m.dangling_edges as u64)
        .counter("dangling_bps", m.dangling_bps())
        .counter("crossings", m.crossings as u64)
        .counter("total_lanes", m.total_lanes as u64)
        .counter("mean_lane_width_x100", m.mean_lane_width_x100)
        .counter("max_lane_width", m.max_lane_width as u64)
        .counter("edge_length", m.total_edge_length as u64)
        .counter("bends", m.bends as u64)
        .counter("stability_bps", stability_bps)
        .metric("peak_rss_kib", peak_rss_kib() as f64)
}

fn main() {
    let mut report = Report::new("graph_filter_window");
    let opts = &report.opts;

    let tmp = tempfile::tempdir().expect("tempdir");
    let skew_repo = build_clock_skew_fixture(tmp.path());
    let synth = synthetic_multi_branch(4_000);
    let synth_prev = &synth[1..];
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf();
    let has_gitpulse = repo_root.join(".git").exists();
    if has_gitpulse {
        trust_repo(&repo_root);
    }

    let mut cases: Vec<Case> = Vec::new();

    // 1. 9-commit clock-skew fixture: push-down `--since` baseline vs in-memory `since:2026-06-01`
    {
        let skew_dir = skew_repo.clone();
        cases.push(Case::new("clock-skew baseline plain --since", move || {
            let out = Command::new("git")
                .args(["log", "--format=%H", "--since=2026-06-01"])
                .current_dir(&skew_dir)
                .output_locked()
                .expect("git log --since");
            let matched = String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|l| !l.is_empty())
                .count();
            Sample::default()
                .counter("recalled", matched as u64)
                .counter("expected", 8)
                .counter("recall_bps", (matched as u64 * 10_000) / 8)
                .metric("peak_rss_kib", peak_rss_kib() as f64)
        }));
    }
    {
        let skew_dir = skew_repo.clone();
        cases.push(Case::new(
            "clock-skew in-memory since:2026-06-01",
            move || {
                let repo_str = skew_dir.to_string_lossy().into_owned();
                let filter = CommitFilter::parse("since:2026-06-01");
                let (raw, _) = GitReader::read_commit_history_paged_with_bodies(
                    &repo_str,
                    0,
                    50,
                    None,
                    HistoryWalkFilter::default(),
                    RefScope::Named,
                )
                .expect("walk");
                let rows = solve_in_memory(&raw, None, &filter, 50, &[], None);
                let m = LayoutMetrics::from_rows(&rows);
                record_metrics(
                    Sample::default()
                        .counter("recalled", rows.len() as u64)
                        .counter("expected", 8)
                        .counter("recall_bps", (rows.len() as u64 * 10_000) / 8),
                    &m,
                    10_000,
                )
            },
        ));
    }

    // 2. Synthetic 4,000-commit multi-branch history: first window & incremental update
    for query in ["grep:graph", "no-merges", "first-parent"] {
        let synth_ref = synth.clone();
        let synth_prev_ref = synth_prev.to_vec();
        let filter = CommitFilter::parse(query);
        cases.push(Case::new(
            format!("synthetic 4k baseline {query}"),
            move || {
                let rows = solve_pushdown_baseline(&synth_ref, None, &filter, 500, &[], None);
                let prev = solve_pushdown_baseline(&synth_prev_ref, None, &filter, 500, &[], None);
                let m = LayoutMetrics::from_rows(&rows);
                let stab = layout_stability_bps(&prev, &rows);
                std::hint::black_box(&rows);
                record_metrics(Sample::default(), &m, stab)
            },
        ));

        let synth_ref = synth.clone();
        let synth_prev_ref = synth_prev.to_vec();
        let filter = CommitFilter::parse(query);
        cases.push(Case::new(
            format!("synthetic 4k in-memory first-window {query}"),
            move || {
                let rows = solve_in_memory(&synth_ref, None, &filter, 500, &[], None);
                let prev = solve_in_memory(&synth_prev_ref, None, &filter, 500, &[], None);
                let m = LayoutMetrics::from_rows(&rows);
                let stab = layout_stability_bps(&prev, &rows);
                std::hint::black_box(&rows);
                record_metrics(Sample::default(), &m, stab)
            },
        ));

        // Incremental update time (single re-solve on shifted window)
        let synth_inc = synth.clone();
        let filter_inc = CommitFilter::parse(query);
        cases.push(Case::new(
            format!("synthetic 4k in-memory incremental {query}"),
            move || {
                let rows = solve_in_memory(&synth_inc[..1_000], None, &filter_inc, 250, &[], None);
                let m = LayoutMetrics::from_rows(&rows);
                std::hint::black_box(&rows);
                record_metrics(Sample::default(), &m, 10_000)
            },
        ));
    }

    // 3. Real GitPulse repository (if available in checkout)
    if has_gitpulse {
        let repo_str = repo_root.to_string_lossy().into_owned();
        let refs = list_ref_decorations(&repo_str, RefScope::Named)
            .map(|l| l.decorations)
            .unwrap_or_default();
        let head_id = GitReader::head_id(&repo_str).ok();
        let max_commits = 1_000usize;
        let scan_limit = bounded_scan_limit(max_commits);

        for query in ["grep:graph", "grep:fix", "no-merges", "first-parent"] {
            let filter = CommitFilter::parse(query);
            let r_str = repo_str.clone();
            let refs_c = refs.clone();
            let head_c = head_id.clone();
            cases.push(Case::new(format!("gitpulse baseline {query}"), move || {
                let (raw, bodies) = GitReader::read_commit_history_paged_with_bodies(
                    &r_str,
                    0,
                    scan_limit,
                    Some("HEAD"),
                    HistoryWalkFilter {
                        path: None,
                        include_body: filter.requires_body(),
                    },
                    RefScope::Named,
                )
                .expect("walk gitpulse");
                let rows = solve_pushdown_baseline(
                    &raw,
                    bodies.as_deref(),
                    &filter,
                    max_commits,
                    &refs_c,
                    head_c.as_deref(),
                );
                let prev = solve_pushdown_baseline(
                    &raw[1.min(raw.len())..],
                    bodies.as_deref().map(|b| &b[1.min(b.len())..]),
                    &filter,
                    max_commits,
                    &refs_c,
                    head_c.as_deref(),
                );
                let m = LayoutMetrics::from_rows(&rows);
                let stab = layout_stability_bps(&prev, &rows);
                std::hint::black_box(&rows);
                record_metrics(Sample::default(), &m, stab)
            }));

            let filter = CommitFilter::parse(query);
            let r_str = repo_str.clone();
            let refs_c = refs.clone();
            let head_c = head_id.clone();
            cases.push(Case::new(
                format!("gitpulse in-memory {query}"),
                move || {
                    let (raw, bodies) = GitReader::read_commit_history_paged_with_bodies(
                        &r_str,
                        0,
                        scan_limit,
                        Some("HEAD"),
                        HistoryWalkFilter {
                            path: None,
                            include_body: filter.requires_body(),
                        },
                        RefScope::Named,
                    )
                    .expect("walk gitpulse");
                    let rows = solve_in_memory(
                        &raw,
                        bodies.as_deref(),
                        &filter,
                        max_commits,
                        &refs_c,
                        head_c.as_deref(),
                    );
                    let prev = solve_in_memory(
                        &raw[1.min(raw.len())..],
                        bodies.as_deref().map(|b| &b[1.min(b.len())..]),
                        &filter,
                        max_commits,
                        &refs_c,
                        head_c.as_deref(),
                    );
                    let m = LayoutMetrics::from_rows(&rows);
                    let stab = layout_stability_bps(&prev, &rows);
                    std::hint::black_box(&rows);
                    record_metrics(Sample::default(), &m, stab)
                },
            ));
        }
    }

    let rows = interleave(cases, opts.samples(5), opts.warmup(1));
    report.note(
        "Compares ec25ad7464 push-down baseline (dropping intermediate commits without parent \
         rewriting) against bounded in-memory non-path evaluation + simplify_history_reporting \
         over GitPulse, a 4k synthetic multi-branch history, and the 9-commit clock-skew fixture."
            .to_string(),
    );
    report.extend(rows);
    report.finish();
}
