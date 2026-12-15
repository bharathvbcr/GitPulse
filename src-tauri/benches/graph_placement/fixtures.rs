//! Three-tier fixture loaders and generators for `graph_placement`.
//!
//! * **Tier 1**: Committed anonymized real-history DAG snapshots under
//!   `src-tauri/benches/fixtures/graph_placement/`.
//! * **Tier 2**: Deterministic 100k-commit many-worktree / many-branch
//!   synthetic generator covering octopus merges, criss-cross merges, orphan
//!   roots, grafts, and shallow boundaries (`UNKNOWN_PARENT`).
//! * **Tier 3**: External real repository loader (`--repo` or
//!   `GITPULSE_BENCH_MONOREPO_DIR`) for nightly stress evaluation on a
//!   CI-cached treeless monorepo clone.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use waylode_lib::graph::{RawCommitNode, UNKNOWN_PARENT};
use waylode_lib::procguard::LockedSpawn;

/// Deterministic SplitMix64 PRNG so synthetic fixtures are bit-for-bit
/// identical across all OSes, architectures, and Rust versions.
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        debug_assert!(upper > 0);
        (self.next_u64() as usize) % upper
    }
}

/// Constructs a lightweight synthetic [`RawCommitNode`] from an anonymized id
/// and parent list.
fn make_node(index: usize, id: String, parent_ids: Vec<String>) -> RawCommitNode {
    RawCommitNode {
        summary: format!("commit {id}"),
        id,
        parent_ids,
        timestamp: 1_700_000_000 + index as i64,
        author_name: "Bench".to_string(),
        author_email: "bench@example.com".to_string(),
    }
}

/// Parses a compact `.dag` snapshot file (`<id> [parent ...]`, `#` comments,
/// `_` denoting [`UNKNOWN_PARENT`]) into topologically sorted commits.
pub fn parse_dag_snapshot(text: &str) -> Vec<RawCommitNode> {
    let mut commits = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(id) = parts.next() else {
            continue;
        };
        let parent_ids: Vec<String> = parts
            .map(|token| {
                if token == "_" {
                    UNKNOWN_PARENT.to_string()
                } else {
                    token.to_string()
                }
            })
            .collect();
        let idx = commits.len();
        commits.push(make_node(idx, id.to_string(), parent_ids));
    }
    commits
}

/// Resolves the directory containing committed Tier 1 `.dag` snapshots.
pub fn committed_fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("benches")
        .join("fixtures")
        .join("graph_placement")
}

/// Loads a committed Tier 1 anonymized real-history DAG snapshot by filename.
pub fn load_committed_snapshot(filename: &str) -> Vec<RawCommitNode> {
    let path = committed_fixtures_dir().join(filename);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("failed to read fixture {}: {err}", path.display()));
    parse_dag_snapshot(&text)
}

/// Summary of special topologies embedded by [`generate_many_worktree_history`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyntheticTopologyStats {
    pub total_commits: usize,
    pub octopus_merges: usize,
    pub criss_cross_pairs: usize,
    pub orphan_roots: usize,
    pub grafts: usize,
    pub shallow_boundaries: usize,
}

/// Generates a deterministic, topologically sorted (newest-first) commit DAG
/// simulating many concurrent worktrees and feature branches.
///
/// Explicitly embeds:
/// - **Many active worktrees/branches** (20 concurrent branch heads cycling
///   through forks, advances, and merges back into mainline).
/// - **Octopus merges** (3 to 5 parents).
/// - **Criss-cross merges** (pairs of branches merging each other's prior
///   commits before converging).
/// - **Orphan roots** (commits with zero parents mid-history).
/// - **Grafts** (commits reparented onto older cross-branch ancestors).
/// - **Shallow boundaries** (commits whose parent list includes
///   [`UNKNOWN_PARENT`]).
pub fn generate_many_worktree_history(
    count: usize,
    seed: u64,
) -> (Vec<RawCommitNode>, SyntheticTopologyStats) {
    if count == 0 {
        return (Vec::new(), SyntheticTopologyStats::default());
    }

    let mut rng = SplitMix64::new(seed);
    let mut stats = SyntheticTopologyStats {
        total_commits: count,
        ..SyntheticTopologyStats::default()
    };

    // Build oldest-first (`0..count`), then reverse to newest-first so every
    // parent strictly appears at a larger row index than its child.
    let mut parents_of: Vec<Vec<String>> = Vec::with_capacity(count);
    let id_of = |i: usize| format!("w{i:06}");

    const MAX_WORKTREES: usize = 20;
    // Active branch heads (index 0 is mainline; 1.. are worktree/feature heads).
    let mut heads: Vec<usize> = Vec::with_capacity(MAX_WORKTREES);
    let mut pending_criss_cross: Option<(usize, usize, usize, usize)> = None;

    for i in 0..count {
        if i == 0 {
            parents_of.push(Vec::new());
            heads.push(0);
            continue;
        }

        // Complete the second half of a criss-cross merge pair when queued.
        if let Some((slot_a, slot_b, old_a, old_b)) = pending_criss_cross.take() {
            if slot_b < heads.len() {
                let b_head = heads[slot_b];
                let mut ps = vec![id_of(b_head)];
                if old_a != b_head {
                    ps.push(id_of(old_a));
                }
                parents_of.push(ps);
                heads[slot_b] = i;
                stats.criss_cross_pairs += 1;
                let _ = (slot_a, old_b);
                continue;
            }
        }

        // Periodic special topologies so every scale (1k..100k) exercises all
        // edge cases deterministically.
        if i % 997 == 173 {
            // Orphan root mid-history.
            parents_of.push(Vec::new());
            if heads.len() < MAX_WORKTREES {
                heads.push(i);
            } else {
                let slot = 1 + rng.gen_range(heads.len() - 1);
                heads[slot] = i;
            }
            stats.orphan_roots += 1;
            continue;
        }

        if i % 1009 == 311 {
            // Shallow boundary commit with UNKNOWN_PARENT.
            parents_of.push(vec![UNKNOWN_PARENT.to_string()]);
            if heads.len() < MAX_WORKTREES {
                heads.push(i);
            } else {
                let slot = 1 + rng.gen_range(heads.len() - 1);
                heads[slot] = i;
            }
            stats.shallow_boundaries += 1;
            continue;
        }

        if i % 401 == 97 && heads.len() >= 4 {
            // Octopus merge (3 to 5 distinct parents) onto mainline or a worktree.
            let target_slot = if i % 2 == 0 {
                0
            } else {
                1 + rng.gen_range(heads.len() - 1)
            };
            let arity = 3 + rng.gen_range(3); // 3..=5
            let mut chosen = Vec::with_capacity(arity);
            let mut seen = HashSet::new();
            let first = heads[target_slot];
            chosen.push(id_of(first));
            seen.insert(first);
            for _ in 0..(arity * 3) {
                if chosen.len() >= arity {
                    break;
                }
                let slot = rng.gen_range(heads.len());
                let candidate = heads[slot];
                if seen.insert(candidate) {
                    chosen.push(id_of(candidate));
                }
            }
            if chosen.len() >= 3 {
                stats.octopus_merges += 1;
            }
            parents_of.push(chosen);
            heads[target_slot] = i;
            continue;
        }

        if i % 353 == 59 && heads.len() >= 3 && i + 1 < count {
            // Initiate a criss-cross merge between two worktree branches.
            let slot_a = 1 + rng.gen_range(heads.len() - 1);
            let mut slot_b = 1 + rng.gen_range(heads.len() - 1);
            if slot_b == slot_a {
                slot_b = if slot_a == 1 {
                    2.min(heads.len() - 1)
                } else {
                    1
                };
            }
            if slot_a != slot_b {
                let old_a = heads[slot_a];
                let old_b = heads[slot_b];
                if old_a != old_b {
                    parents_of.push(vec![id_of(old_a), id_of(old_b)]);
                    heads[slot_a] = i;
                    pending_criss_cross = Some((slot_a, slot_b, old_a, old_b));
                    continue;
                }
            }
        }

        if i % 521 == 211 && i > 64 {
            // Graft: connect a worktree head to an older ancestor across branches.
            let slot = 1 + rng.gen_range(heads.len().saturating_sub(1).max(1));
            let base_slot = slot.min(heads.len() - 1);
            let current = heads[base_slot];
            let jump = 16 + rng.gen_range(i.min(512) - 16);
            let grafted_ancestor = i - jump;
            let mut ps = vec![id_of(current)];
            if grafted_ancestor != current {
                ps.push(id_of(grafted_ancestor));
            }
            parents_of.push(ps);
            heads[base_slot] = i;
            stats.grafts += 1;
            continue;
        }

        // Standard worktree lifecycle: fork, advance, or merge back to mainline.
        let roll = rng.gen_range(100);
        if roll < 14 && heads.len() < MAX_WORKTREES {
            // Fork a new worktree branch from mainline or an active branch.
            let from_slot = if rng.gen_range(100) < 70 {
                0
            } else {
                rng.gen_range(heads.len())
            };
            parents_of.push(vec![id_of(heads[from_slot])]);
            heads.push(i);
        } else if roll < 32 && heads.len() > 2 {
            // Merge a worktree branch back into mainline (slot 0) and optionally
            // retire that worktree slot so branch lifetimes churn realistically.
            let branch_slot = 1 + rng.gen_range(heads.len() - 1);
            let main_head = heads[0];
            let side_head = heads[branch_slot];
            if main_head != side_head {
                parents_of.push(vec![id_of(main_head), id_of(side_head)]);
            } else {
                parents_of.push(vec![id_of(main_head)]);
            }
            heads[0] = i;
            if rng.gen_range(100) < 65 {
                heads.swap_remove(branch_slot);
            }
        } else if roll < 42 && heads.len() > 2 {
            // Sync mainline into a worktree branch (back-merge).
            let branch_slot = 1 + rng.gen_range(heads.len() - 1);
            let side_head = heads[branch_slot];
            let main_head = heads[0];
            if side_head != main_head {
                parents_of.push(vec![id_of(side_head), id_of(main_head)]);
            } else {
                parents_of.push(vec![id_of(side_head)]);
            }
            heads[branch_slot] = i;
        } else {
            // Linear commit on mainline or a worktree branch.
            let slot = if rng.gen_range(100) < 30 {
                0
            } else {
                rng.gen_range(heads.len())
            };
            parents_of.push(vec![id_of(heads[slot])]);
            heads[slot] = i;
        }
    }

    // Reverse into newest-first topological order.
    let mut commits = Vec::with_capacity(count);
    for (row_idx, orig_idx) in (0..count).rev().enumerate() {
        commits.push(make_node(
            row_idx,
            id_of(orig_idx),
            std::mem::take(&mut parents_of[orig_idx]),
        ));
    }

    (commits, stats)
}

/// Loads up to `max_commits` topologically ordered commits from a local Git
/// repository (Tier 3 nightly monorepo stress fixture).
pub fn load_git_repo_history(
    repo_dir: &Path,
    max_commits: usize,
) -> Result<Vec<RawCommitNode>, String> {
    let limit = max_commits.to_string();
    let output = std::process::Command::new("git")
        .args([
            "-C",
            repo_dir
                .to_str()
                .ok_or_else(|| format!("non-UTF-8 repo path: {}", repo_dir.display()))?,
            "log",
            "--topo-order",
            "--parents",
            "-n",
            &limit,
            "--format=%H %P",
        ])
        .output_locked()
        .map_err(|err| format!("failed to spawn git log in {}: {err}", repo_dir.display()))?;

    if !output.status.success() {
        return Err(format!(
            "git log failed in {}: {}",
            repo_dir.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut commits = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(id) = parts.next() else {
            continue;
        };
        let parent_ids: Vec<String> = parts.map(ToString::to_string).collect();
        let idx = commits.len();
        commits.push(make_node(idx, id.to_string(), parent_ids));
    }
    Ok(commits)
}
