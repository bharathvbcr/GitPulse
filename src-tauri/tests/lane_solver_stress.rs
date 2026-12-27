// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Scale and pathology stress for the stable-column lane solver.
//!
//! The fuzz suite covers the input space at small sizes; this suite covers
//! the AXES that break allocators: history depth (100k rows), merge arity
//! (500-parent octopus), reservation span (a column held across 50k rows),
//! and corrupt-input storms (duplicate ids, empty parents). Time bounds
//! are deliberately generous — they exist to catch an accidental O(n²)
//! regression, not to benchmark.

// The hermetic test environment: a per-process home, git config and trust
// store, rewritten before `main`. See `src/test_support/env.rs`.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::collections::HashSet;
use std::time::{Duration, Instant};
use waylode_lib::graph::{LaneSolver, RawCommitNode, VisualCommitRow};

fn make_commit(id: String, parents: Vec<String>) -> RawCommitNode {
    RawCommitNode {
        summary: format!("commit {id}"),
        id,
        parent_ids: parents,
        timestamp: 0,
        author_name: "Stress".to_string(),
        author_email: "stress@example.com".to_string(),
    }
}

fn max_lane_used(rows: &[VisualCommitRow]) -> u32 {
    rows.iter()
        .flat_map(|r| {
            std::iter::once(r.lane)
                .chain(r.active_lanes.iter().copied())
                .chain(
                    r.connections
                        .iter()
                        .filter(|c| !c.is_dangling)
                        .map(|c| c.to_lane),
                )
        })
        .max()
        .unwrap_or(0)
}

fn assert_basic_row_sanity(rows: &[VisualCommitRow]) {
    for (i, row) in rows.iter().enumerate() {
        assert!(
            row.active_lanes.contains(&row.lane),
            "row {i} lane missing from active_lanes"
        );
        assert!(
            row.active_lanes.windows(2).all(|w| w[0] < w[1]),
            "row {i} active_lanes not strictly ascending"
        );
        assert_eq!(row.active_lanes.len(), row.active_lane_colors.len());
        assert_eq!(row.connections.len(), row.parent_ids.len());
    }
}

fn timed(
    label: &str,
    budget: Duration,
    f: impl FnOnce() -> Vec<VisualCommitRow>,
) -> Vec<VisualCommitRow> {
    let start = Instant::now();
    let rows = f();
    let elapsed = start.elapsed();
    assert!(
        elapsed < budget,
        "{label} took {elapsed:?} (budget {budget:?}) — a complexity regression, not a slow machine"
    );
    rows
}

#[test]
fn linear_100k_rows_solve_on_one_lane_in_linear_time() {
    const N: usize = 100_000;
    let commits: Vec<RawCommitNode> = (0..N)
        .map(|i| {
            let parents = if i + 1 < N {
                vec![format!("c{}", i + 1)]
            } else {
                Vec::new()
            };
            make_commit(format!("c{i}"), parents)
        })
        .collect();
    let rows = timed("linear 100k", Duration::from_secs(10), || {
        LaneSolver::new(12).solve(commits.to_vec())
    });
    assert_eq!(rows.len(), N);
    assert!(
        rows.iter().all(|r| r.lane == 0),
        "linear history must stay on lane 0"
    );
    assert!(
        rows[..N - 1].iter().all(|r| r.connections.len() == 1
            && !r.connections[0].is_dangling
            && r.connections[0].to_row_offset == 1),
        "linear edges must all be adjacent and live"
    );
    assert_eq!(max_lane_used(&rows), 0);
}

#[test]
fn merge_heavy_100k_rows_stay_narrow_and_fast() {
    // ~16.6k cycles of the 6-commit merge pattern from the unit suite:
    // a mainline of merges with a feature and a dummy branch per cycle.
    const CYCLES: usize = 16_600;
    let mut commits = Vec::with_capacity(CYCLES * 6 + 1);
    for i in (0..CYCLES).rev() {
        let mainline = if i == 0 {
            "root".to_string()
        } else {
            format!("m{}", i - 1)
        };
        commits.push(make_commit(format!("t{i}"), vec![format!("d{i}")]));
        commits.push(make_commit(format!("e{i}"), vec![format!("m{i}")]));
        commits.push(make_commit(format!("d{i}"), vec![format!("dp{i}")]));
        commits.push(make_commit(format!("dp{i}"), vec![]));
        commits.push(make_commit(
            format!("m{i}"),
            vec![mainline, format!("f{i}")],
        ));
        commits.push(make_commit(format!("f{i}"), vec![]));
    }
    commits.push(make_commit("root".to_string(), vec![]));

    let rows = timed("merge-heavy 100k", Duration::from_secs(15), || {
        LaneSolver::new(12).solve(commits.to_vec())
    });
    assert_eq!(rows.len(), commits.len());
    assert_basic_row_sanity(&rows);
    let width = max_lane_used(&rows) + 1;
    assert!(
        width <= 6,
        "a bounded repeating pattern must keep bounded width, got {width}"
    );

    // Determinism at scale.
    let again = LaneSolver::new(12).solve(commits.to_vec());
    assert_eq!(rows, again, "100k-row solve is nondeterministic");
}

#[test]
fn octopus_500_parents_allocates_500_distinct_columns() {
    const P: usize = 500;
    let parents: Vec<String> = (0..P).map(|i| format!("p{i}")).collect();
    let mut commits = vec![make_commit("m".to_string(), parents.clone())];
    for p in &parents {
        commits.push(make_commit(p.clone(), vec!["root".to_string()]));
    }
    commits.push(make_commit("root".to_string(), vec![]));

    let rows = timed("octopus 500", Duration::from_secs(5), || {
        LaneSolver::new(12).solve(commits.to_vec())
    });
    assert_basic_row_sanity(&rows);
    let lanes: HashSet<u32> = rows[1..=P].iter().map(|r| r.lane).collect();
    assert_eq!(lanes.len(), P, "each octopus parent needs its own column");
    assert_eq!(
        max_lane_used(&rows) + 1,
        P as u32,
        "width must equal the genuine peak"
    );
}

/// A column reserved across 50k rows: a merge pulls in a branch whose only
/// commit sits at the bottom of the window. Every intermediate row must
/// carry the reservation (that is what the renderer draws and the hit-test
/// reads), and the solve must stay linear despite the span.
#[test]
fn reservation_spanning_50k_rows_is_active_the_whole_way() {
    const N: usize = 50_002;
    let mut commits = Vec::with_capacity(N);
    commits.push(make_commit(
        "m".to_string(),
        vec!["f0".to_string(), "far".to_string()],
    ));
    for i in 0..N - 3 {
        commits.push(make_commit(format!("f{i}"), vec![format!("f{}", i + 1)]));
    }
    commits.push(make_commit(format!("f{}", N - 3), vec![]));
    commits.push(make_commit("far".to_string(), vec![]));

    let rows = timed("50k-span reservation", Duration::from_secs(10), || {
        LaneSolver::new(12).solve(commits.to_vec())
    });
    let far = rows.last().expect("far row");
    assert_eq!(far.id, "far");
    for probe in [1usize, 1_000, 25_000, N - 2] {
        assert!(
            rows[probe].active_lanes.contains(&far.lane),
            "row {probe} lost the 50k-row reservation for column {}",
            far.lane
        );
    }
    let merge_edge = rows[0]
        .connections
        .iter()
        .find(|c| c.is_merge)
        .expect("merge edge");
    assert_eq!(merge_edge.to_lane, far.lane);
    assert_eq!(merge_edge.to_row_offset as usize, N - 1);
}

#[test]
fn duplicate_id_storm_is_deterministic_and_bounded() {
    const N: usize = 10_000;
    let commits: Vec<RawCommitNode> = (0..N)
        .map(|_| make_commit("dup".to_string(), vec!["dup".to_string()]))
        .collect();
    let rows = timed("duplicate-id storm", Duration::from_secs(5), || {
        LaneSolver::new(12).solve(commits.to_vec())
    });
    assert_eq!(rows.len(), N);
    assert_basic_row_sanity(&rows);
    // Every parent reference resolves to the FIRST occurrence (row 0),
    // which is never below any row — every edge must dangle.
    assert!(
        rows.iter()
            .all(|r| r.connections.iter().all(|c| c.is_dangling)),
        "self/duplicate parents must all dangle"
    );
    // Stub padding gives each one-row segment a two-row footprint, and
    // column 0 belongs to the pinned mainline (row 0's chain) for the whole
    // window, so the storm alternates on the two columns beside it. It
    // still may not grow past that overlap.
    assert!(max_lane_used(&rows) <= 2, "duplicate storm leaked columns");
    assert!(
        rows[1..].iter().all(|r| r.lane != 0),
        "a storm row was drawn on the mainline column"
    );
    let again = LaneSolver::new(12).solve(commits.to_vec());
    assert_eq!(rows, again);
}

#[test]
fn empty_parent_storm_never_allocates_columns() {
    const N: usize = 10_000;
    let commits: Vec<RawCommitNode> = (0..N)
        .map(|i| {
            make_commit(
                format!("c{i}"),
                vec![String::new(), String::new(), String::new()],
            )
        })
        .collect();
    let rows = timed("empty-parent storm", Duration::from_secs(5), || {
        LaneSolver::new(12).solve(commits.to_vec())
    });
    assert_basic_row_sanity(&rows);
    for row in &rows {
        assert_eq!(row.connections.len(), 3);
        for conn in &row.connections {
            assert!(conn.is_dangling);
            assert_eq!(conn.to_lane, row.lane, "empty parent invented a column");
        }
    }
    // Two-row stub footprints alternate on the two columns beside the
    // pinned mainline column (row 0's, for the whole window).
    assert!(
        max_lane_used(&rows) <= 2,
        "empty-parent storm leaked columns"
    );
    assert!(
        rows[1..].iter().all(|r| r.lane != 0),
        "a storm row was drawn on the mainline column"
    );
}

/// Fifty branches all closing into one deep parent while unrelated tips
/// come and go: every closing column stays reserved for its whole descent
/// (no filler may land on one), and the fillers all share ONE recycled
/// column beyond them — exclusivity without width creep.
#[test]
fn fifty_in_flight_closes_hold_their_columns_against_churn() {
    const CLOSERS: usize = 50;
    const FILLERS: usize = 100;
    let mut commits = Vec::new();
    for i in 0..CLOSERS {
        commits.push(make_commit(format!("t{i}"), vec!["base".to_string()]));
    }
    for i in 0..FILLERS {
        commits.push(make_commit(format!("fill{i}"), vec![]));
    }
    commits.push(make_commit("base".to_string(), vec![]));

    let rows = LaneSolver::new(12).solve(commits.to_vec());
    assert_basic_row_sanity(&rows);
    let base_idx = rows.len() - 1;

    let closer_lanes: HashSet<u32> = rows[..CLOSERS].iter().map(|r| r.lane).collect();
    assert_eq!(
        closer_lanes.len(),
        CLOSERS,
        "closers must hold distinct columns"
    );
    for row in &rows[CLOSERS..CLOSERS + FILLERS] {
        assert!(
            !closer_lanes.contains(&row.lane),
            "filler {} landed on a column with an in-flight close",
            row.id
        );
    }
    // t0 continues into base (first claim); t1..t49 close into t0's column
    // at base's row. 49 descents + t0's own line + one filler column.
    assert_eq!(
        max_lane_used(&rows) + 1,
        CLOSERS as u32 + 1,
        "fillers must recycle one column beyond the closers, not grow"
    );
    let t1 = &rows[1];
    assert_eq!(
        1 + t1.connections[0].to_row_offset as usize,
        base_idx,
        "closes must land on base"
    );
}

/// Deterministic SplitMix64 PRNG so property-based scale tests reproduce
/// identically across runs and platforms.
struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn range(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % upper
    }
}

/// Verifies `(row, col)` non-overlap across commits, active lanes, and
/// in-flight closing connectors, plus exact parent-lane landing, matching
/// `tests/graph_placement.rs::assert_no_cell_collisions` in `O(N log N)` time
/// so it scales cleanly to 100k-row wide graphs.
fn assert_no_cell_collisions(rows: &[VisualCommitRow], seed: u64) {
    let max_lane = max_lane_used(rows) as usize;
    let mut lane_commit_rows: Vec<Vec<usize>> = vec![Vec::new(); max_lane + 1];

    for (i, row) in rows.iter().enumerate() {
        assert_eq!(
            row.active_lanes.len(),
            row.active_lane_colors.len(),
            "seed {seed:#x} row {i}: active_lanes/colors len mismatch"
        );
        assert!(
            row.active_lanes.windows(2).all(|w| w[0] < w[1]),
            "seed {seed:#x} row {i}: active_lanes not strictly ascending"
        );
        let pos = row
            .active_lanes
            .binary_search(&row.lane)
            .unwrap_or_else(|_| {
                panic!(
                    "seed {seed:#x} row {i} ({}): lane {} missing from active_lanes",
                    row.id, row.lane
                )
            });
        assert_eq!(
            row.active_lane_colors[pos], row.color_index,
            "seed {seed:#x} row {i} ({}): active_lane_colors mismatch",
            row.id
        );
        assert_eq!(
            row.connections.len(),
            row.parent_ids.len(),
            "seed {seed:#x} row {i}: connections/parent_ids len mismatch"
        );
        lane_commit_rows[row.lane as usize].push(i);
    }

    for (i, row) in rows.iter().enumerate() {
        for (k, conn) in row.connections.iter().enumerate() {
            if conn.is_dangling {
                continue;
            }
            let target = i + conn.to_row_offset as usize;
            assert!(
                target < rows.len(),
                "seed {seed:#x} row {i} conn {k}: target {target} out of bounds"
            );
            assert_eq!(
                conn.to_lane, rows[target].lane,
                "seed {seed:#x} row {i} ({}) conn {k}: landed on lane {} instead of parent {}'s lane {}",
                row.id, conn.to_lane, rows[target].id, rows[target].lane
            );
            if k == 0 && conn.from_lane != conn.to_lane {
                let col_rows = &lane_commit_rows[conn.from_lane as usize];
                let idx = col_rows.partition_point(|&r| r <= i);
                if let Some(&mid_row) = col_rows.get(idx) {
                    assert!(
                        mid_row >= target,
                        "seed {seed:#x} cell collision at ({mid_row}, {}): commit {} sits on {}'s in-flight closing connector (row {i} -> {target})",
                        conn.from_lane,
                        rows[mid_row].id,
                        row.id
                    );
                }
            }
        }
    }
}

/// Counts horizontal edge crossings across all live non-vertical connections
/// using `O(log W)` binary searches over each check row's sorted `active_lanes`.
fn count_horizontal_crossings(rows: &[VisualCommitRow]) -> (usize, usize) {
    let mut crossings = 0usize;
    let mut non_vertical_edges = 0usize;
    for (i, row) in rows.iter().enumerate() {
        for conn in &row.connections {
            if conn.is_dangling || conn.from_lane == conn.to_lane {
                continue;
            }
            non_vertical_edges += 1;
            let lo = conn.from_lane.min(conn.to_lane);
            let hi = conn.from_lane.max(conn.to_lane);
            let check_row = if conn.is_merge {
                i
            } else {
                (i + conn.to_row_offset as usize).min(rows.len() - 1)
            };
            let lanes = &rows[check_row].active_lanes;
            let start = lanes.partition_point(|&col| col <= lo);
            let end = lanes.partition_point(|&col| col < hi);
            crossings += end.saturating_sub(start);
        }
    }
    (crossings, non_vertical_edges)
}

/// Generates a valid, topologically sorted (newest-first) commit DAG with
/// `total_commits` commits, `concurrent_branches` active side branches,
/// merges (mainline + cross-branch), and periodic shared-base fork/close bursts.
fn generate_wide_merge_history(
    total_commits: usize,
    concurrent_branches: usize,
    seed: u64,
) -> Vec<RawCommitNode> {
    assert!(total_commits > concurrent_branches * 4 + 32);
    let mut rng = SplitMix64::new(seed);
    // Build oldest-to-newest, then reverse so every parent has a strictly
    // larger row index (valid topological order by construction).
    let mut oldest_first: Vec<RawCommitNode> = Vec::with_capacity(total_commits);
    let id_of = |idx: usize| format!("w{idx:06}");

    // Root commit on mainline.
    oldest_first.push(make_commit(id_of(0), Vec::new()));
    let mut main_head: usize = 0;
    let mut shared_bases: Vec<usize> = vec![0];
    let mut branch_heads: Vec<usize> = vec![0; concurrent_branches];

    // Seed initial branches off the root so all `concurrent_branches` are live early.
    for b in 0..concurrent_branches {
        let idx = oldest_first.len();
        oldest_first.push(make_commit(id_of(idx), vec![id_of(0)]));
        branch_heads[b] = idx;
    }

    // Reserve the final `concurrent_branches + 2` slots so every branch has a
    // live tip near the top of the graph (ensuring peak width >= concurrent_branches).
    let body_limit = total_commits - (concurrent_branches + 2);
    while oldest_first.len() < body_limit {
        let idx = oldest_first.len();
        let roll = rng.range(100);
        if roll < 12 {
            // Advance mainline, merging a random active branch ~half the time.
            let parents = if roll < 6 {
                let b = rng.range(concurrent_branches);
                let b_head = branch_heads[b];
                if b_head != main_head {
                    // Re-anchor branch `b` to a shared release base so it creates
                    // a deferred-close burst when reversed.
                    let base = shared_bases[rng.range(shared_bases.len())];
                    branch_heads[b] = base;
                    vec![id_of(main_head), id_of(b_head)]
                } else {
                    vec![id_of(main_head)]
                }
            } else {
                vec![id_of(main_head)]
            };
            oldest_first.push(make_commit(id_of(idx), parents));
            main_head = idx;
            if shared_bases.len() < 32 && idx % 2048 < 16 {
                shared_bases.push(main_head);
            }
        } else if roll < 18 {
            // Shared-base burst: re-fork a small wave of branches from the latest
            // mainline commit so many branches share the same close_target row.
            let base = main_head;
            if *shared_bases.last().unwrap_or(&0) != base {
                shared_bases.push(base);
                if shared_bases.len() > 16 {
                    shared_bases.remove(0);
                }
            }
            let wave = (4 + rng.range(6)).min(body_limit - oldest_first.len());
            for _ in 0..wave {
                let b = rng.range(concurrent_branches);
                let c_idx = oldest_first.len();
                oldest_first.push(make_commit(id_of(c_idx), vec![id_of(base)]));
                branch_heads[b] = c_idx;
            }
        } else if roll < 28 {
            // Cross-branch merge between two distinct active branches.
            let b1 = rng.range(concurrent_branches);
            let mut b2 = rng.range(concurrent_branches);
            if b2 == b1 {
                b2 = (b1 + 1) % concurrent_branches;
            }
            let p1 = branch_heads[b1];
            let p2 = branch_heads[b2];
            let parents = if p1 != p2 {
                vec![id_of(p1), id_of(p2)]
            } else {
                vec![id_of(p1)]
            };
            oldest_first.push(make_commit(id_of(idx), parents));
            branch_heads[b1] = idx;
        } else {
            // Linear commit on a random active branch.
            let b = rng.range(concurrent_branches);
            let p = branch_heads[b];
            oldest_first.push(make_commit(id_of(idx), vec![id_of(p)]));
            branch_heads[b] = idx;
        }
    }

    // Finalize all branch tips + mainline tip at the top of the history.
    for b in 0..concurrent_branches {
        if oldest_first.len() >= total_commits - 1 {
            break;
        }
        let idx = oldest_first.len();
        let p = branch_heads[b];
        oldest_first.push(make_commit(id_of(idx), vec![id_of(p)]));
        branch_heads[b] = idx;
    }
    while oldest_first.len() < total_commits {
        let idx = oldest_first.len();
        oldest_first.push(make_commit(id_of(idx), vec![id_of(main_head)]));
        main_head = idx;
    }

    oldest_first.reverse();
    oldest_first
}

/// Generates a 100k-commit history where `concurrent_closers` (>128) branches
/// close into shared release base commits amid merges and churn, directly
/// stressing the Fenwick-tree row occupancy cache on wide graphs.
fn generate_shared_base_closing_burst(
    total_commits: usize,
    concurrent_closers: usize,
    seed: u64,
) -> Vec<RawCommitNode> {
    assert!(total_commits > concurrent_closers * 3 + 64);
    let mut rng = SplitMix64::new(seed);
    let mut oldest_first: Vec<RawCommitNode> = Vec::with_capacity(total_commits);
    let id_of = |idx: usize| format!("sb{idx:06}");

    oldest_first.push(make_commit(id_of(0), Vec::new()));
    let mut main_head = 0usize;

    // Create 4 shared release base commits spaced across the 100k history,
    // each with a burst of `concurrent_closers` branches forking from it.
    let waves = 4usize;
    let wave_span = (total_commits - concurrent_closers * 2 - 16) / waves;
    let mut active_tips: Vec<usize> = Vec::with_capacity(concurrent_closers);

    for wave in 0..waves {
        let base_idx = oldest_first.len();
        oldest_first.push(make_commit(id_of(base_idx), vec![id_of(main_head)]));
        main_head = base_idx;

        active_tips.clear();
        for _ in 0..concurrent_closers {
            let idx = oldest_first.len();
            oldest_first.push(make_commit(id_of(idx), vec![id_of(base_idx)]));
            active_tips.push(idx);
        }

        let target_len = ((wave + 1) * wave_span).min(total_commits - concurrent_closers - 4);
        while oldest_first.len() < target_len {
            let idx = oldest_first.len();
            let roll = rng.range(100);
            if roll < 10 {
                // Mainline commit merging one of the wave's branches.
                let slot = rng.range(active_tips.len());
                let merged = active_tips[slot];
                let parents = if merged != main_head {
                    vec![id_of(main_head), id_of(merged)]
                } else {
                    vec![id_of(main_head)]
                };
                oldest_first.push(make_commit(id_of(idx), parents));
                main_head = idx;
                // Re-fork that slot from the new mainline commit so width stays
                // bounded near `concurrent_closers` while the wave's remaining
                // branches still close into `base_idx`.
                active_tips[slot] = main_head;
            } else {
                let slot = rng.range(active_tips.len());
                let p = active_tips[slot];
                oldest_first.push(make_commit(id_of(idx), vec![id_of(p)]));
                active_tips[slot] = idx;
            }
        }
    }

    // Emit live tips for all `concurrent_closers` at the top so peak width > 128.
    for tip in &mut active_tips {
        if oldest_first.len() >= total_commits - 1 {
            break;
        }
        let idx = oldest_first.len();
        oldest_first.push(make_commit(id_of(idx), vec![id_of(*tip)]));
        *tip = idx;
    }
    while oldest_first.len() < total_commits {
        let idx = oldest_first.len();
        oldest_first.push(make_commit(id_of(idx), vec![id_of(main_head)]));
        main_head = idx;
    }

    oldest_first.reverse();
    oldest_first
}

#[test]
fn seeded_wide_100k_merge_graphs_preserve_invariants() {
    const TOTAL_COMMITS: usize = 100_000;
    const CONCURRENT_BRANCHES: usize = 56;
    const SEEDS: [u64; 3] = [0x5eed_0001, 0x5eed_0002, 0x5eed_0003];

    for (seed_idx, &seed) in SEEDS.iter().enumerate() {
        let commits = generate_wide_merge_history(TOTAL_COMMITS, CONCURRENT_BRANCHES, seed);
        let rows = timed(
            &format!("wide 100k merge seed {seed:#x}"),
            Duration::from_secs(30),
            || LaneSolver::new(12).solve(commits.clone()),
        );
        assert_eq!(rows.len(), TOTAL_COMMITS);
        assert_no_cell_collisions(&rows, seed);

        let peak_width = max_lane_used(&rows) + 1;
        assert!(
            peak_width >= 50,
            "seed {seed:#x}: expected wide >=50-branch graph, got peak_width={peak_width}"
        );
        assert!(
            peak_width <= (CONCURRENT_BRANCHES as u32) * 3,
            "seed {seed:#x}: unexpected width creep peak_width={peak_width}"
        );

        let (crossings, non_vertical_edges) = count_horizontal_crossings(&rows);
        assert!(
            non_vertical_edges > 0,
            "seed {seed:#x}: expected non-vertical merge/close edges"
        );
        let max_allowed_crossings = non_vertical_edges.saturating_mul(peak_width as usize);
        assert!(
            crossings <= max_allowed_crossings,
            "seed {seed:#x}: crossings {crossings} exceeded upper bound {max_allowed_crossings}"
        );

        if seed_idx == 0 {
            let replay = LaneSolver::new(12).solve(commits);
            assert_eq!(
                rows, replay,
                "seed {seed:#x}: wide 100k solve must be deterministic"
            );
        }
    }
}

#[test]
fn wide_100k_shared_base_closing_burst_exceeds_128_columns_and_stays_fast() {
    const TOTAL_COMMITS: usize = 100_000;
    const CONCURRENT_CLOSERS: usize = 140;
    const SEED: u64 = 0x5eed_0140;

    let commits = generate_shared_base_closing_burst(TOTAL_COMMITS, CONCURRENT_CLOSERS, SEED);
    let rows = timed(
        "wide 100k 140-branch shared-base closing burst",
        Duration::from_secs(30),
        || LaneSolver::new(12).solve(commits),
    );
    assert_eq!(rows.len(), TOTAL_COMMITS);
    assert_no_cell_collisions(&rows, SEED);

    let peak_width = max_lane_used(&rows) + 1;
    assert!(
        peak_width > 128,
        "shared-base closing burst must exceed 128 columns (got {peak_width})"
    );
    assert!(
        peak_width <= (CONCURRENT_CLOSERS as u32) * 2,
        "shared-base closing burst leaked columns (got {peak_width})"
    );

    let (crossings, non_vertical_edges) = count_horizontal_crossings(&rows);
    assert!(non_vertical_edges >= CONCURRENT_CLOSERS);
    assert!(
        crossings <= non_vertical_edges.saturating_mul(peak_width as usize),
        "crossings {crossings} exceeded upper bound for {non_vertical_edges} edges at width {peak_width}"
    );
}
