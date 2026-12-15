//! Read-only DevMap 1-hop blast-cone pre-filter for disjoint-file clean merges.
//!
//! Compiled only when Cargo feature `research-semantic-collision` is enabled,
//! and executed only when `WAYLODE_RESEARCH_SEMANTIC_ORACLE=1` is set at
//! runtime. When either gate is off, `insights::merge_conflicts` runs unchanged.
//!
//! Why this exists: textual `git merge-tree` misses cross-file semantic
//! interactions when two branches edit disjoint files (e.g., lane A changes a
//! function signature in `src/math.rs` while lane B adds a call site in
//! `src/caller.rs`). This research pre-filter checks 1-hop inbound DevMap blast
//! cones (`codeintel::blast::with_pinned_blast_graph`) to separate disjoint
//! pairs whose dependency cones do not intersect (`VerifiedClean`) from pairs
//! with overlapping dependency cones (`SuspectedOverlap`).
//!
//! Guardrails:
//! - Strictly read-only: never spawns compilers or build tools (`cargo check`,
//!   `tsc`, `go vet`, etc.) on repository content and never materializes
//!   scratch trees or mutates `.git/objects`, `.git/index`, or working trees.
//! - Pins a single DevMap index generation (and stacked overlay snapshot) per
//!   pass so cones compared for a pair always come from one consistent graph.
//! - Derives each side's changed paths from the pair's actual Git merge base
//!   (`git merge-base <a_head> <b_head>`) and requires the pinned DevMap index
//!   to match that merge base.
//! - Enforces dedicated budgets completely separate from textual merge checks:
//!   textual `git merge-tree` verdicts always complete first, and optional
//!   ranking uses a short sub-budget (`BLAST_RANKING_BUDGET`).

use crate::codeintel::blast::{with_pinned_blast_graph, PinnedBlastGraph};
use crate::engine::git_cli::git_captured_with_stdin_timeout;
use crate::engine::object_quarantine::MergeCandidate;
use crate::insights::merge_conflicts::PairVerdict;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

/// Runtime environment variable that opts into the read-only blast-cone
/// pre-filter when built with `--features research-semantic-collision`.
pub const ENV_FLAG: &str = "WAYLODE_RESEARCH_SEMANTIC_ORACLE";

/// Dedicated wall-clock budget for all post-merge semantic blast-cone work in
/// one call, completely separate from `merge_conflicts::TOTAL_BUDGET`.
pub const SEMANTIC_TOTAL_BUDGET: Duration = Duration::from_secs(10);

/// Short sub-budget for optional DevMap blast-cone ranking inside
/// `prioritize_pairs`, checked between seed queries so ranking cannot starve
/// textual `git merge-tree` checks.
pub const BLAST_RANKING_BUDGET: Duration = Duration::from_millis(250);

/// Upper bound on changed files queried via DevMap per lane to keep
/// pre-filtering bounded on large commits.
const MAX_BLAST_SEED_FILES: usize = 32;

/// Cap per side for `git diff-tree` changed path sets relative to a pair's
/// merge base.
const MAX_PAIR_DIFF_PATHS: usize = 2048;

/// Per-command cap for `git merge-base` / `git diff-tree` during the semantic
/// pass.
const GIT_HELPER_TIMEOUT: Duration = Duration::from_secs(2);

/// Read-only semantic pre-filter outcome for a `MergeCandidate::Clean`
/// disjoint-file pair.
///
/// Three distinct states: a check that could not establish a consistent basis
/// (timeout/budget exceeded, merge-base or diff-tree failure, stale or
/// unavailable DevMap index, or seed cap reached) is always
/// [`SemanticVerdict::Unknown`] with an explicit reason, never clean.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "semantic_state", rename_all = "snake_case")]
pub enum SemanticVerdict {
    /// Pruned by disjoint 1-hop DevMap blast cones on a fresh, single-generation
    /// index matching the pair's merge base.
    VerifiedClean { pruned_by_blast_cone: bool },
    /// 1-hop DevMap blast cones overlap on these repository-relative paths.
    /// Read-only advisory only: no compiler or build tool is executed.
    SuspectedOverlap { blast_overlap_files: Vec<String> },
    /// Semantic status could not be established (budget exceeded, merge-base or
    /// diff-tree failure, stale/unavailable DevMap index, or seed cap reached).
    Unknown { reason: String },
}

/// Result of comparing 1-hop DevMap blast cones for two disjoint file sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BlastConeOutcome {
    /// The 1-hop blast cones intersect on these repository-relative paths.
    Overlap(Vec<String>),
    /// Both cones were computed from one pinned DevMap generation and do not intersect.
    Disjoint,
    /// DevMap was unavailable, stale, timed out, or could not answer for a changed file.
    Unavailable(String),
}

/// Returns true only when `WAYLODE_RESEARCH_SEMANTIC_ORACLE=1` is set in the
/// process environment (or overridden by a test hook).
pub fn is_enabled() -> bool {
    #[cfg(test)]
    if let Some(override_val) = test_hooks::enabled_override() {
        return override_val;
    }
    std::env::var(ENV_FLAG).ok().as_deref() == Some("1")
}

fn effective_total_budget() -> Duration {
    #[cfg(test)]
    if let Some(d) = test_hooks::total_budget_override() {
        return d;
    }
    SEMANTIC_TOTAL_BUDGET
}

fn effective_ranking_budget() -> Duration {
    #[cfg(test)]
    if let Some(d) = test_hooks::ranking_budget_override() {
        return d;
    }
    BLAST_RANKING_BUDGET
}

/// Computes optional blast-cone overlap boosts for `prioritize_pairs` when
/// `pairs.len() > max_pairs`.
///
/// Strictly bounded by `BLAST_RANKING_BUDGET` (capped by `overall`) and checked
/// between every uncached seed query; if the budget expires or DevMap is
/// unavailable, returns whatever boosts were computed so far and retains
/// textual ordering for remaining candidates.
pub(crate) fn compute_ranking_boosts(
    repo: &Path,
    expected_head: Option<&str>,
    lane_heads: &[&str],
    pairs: &[(usize, usize)],
    changed_by_head: &HashMap<String, HashSet<String>>,
    overall: Instant,
) -> HashMap<(usize, usize), usize> {
    let mut boosts = HashMap::new();
    let now = Instant::now();
    let rank_deadline = now
        .checked_add(effective_ranking_budget())
        .unwrap_or(now)
        .min(overall);
    if Instant::now() >= rank_deadline {
        return boosts;
    }

    let repo_str = repo.to_string_lossy();
    let _ = with_pinned_blast_graph(&repo_str, |pinned| {
        if let Some(expected) = expected_head {
            if pinned.indexed_head() != expected {
                return;
            }
        }
        let mut cache: HashMap<String, Result<HashSet<String>, String>> = HashMap::new();
        for &(i, j) in pairs {
            if Instant::now() >= rank_deadline {
                break;
            }
            let (Some(a), Some(b)) = (
                changed_by_head.get(lane_heads[i]),
                changed_by_head.get(lane_heads[j]),
            ) else {
                continue;
            };
            if a.is_empty() || b.is_empty() || !a.is_disjoint(b) {
                continue;
            }
            if let BlastConeOutcome::Overlap(files) =
                blast_cone_overlap_pinned(pinned, &mut cache, a, b, rank_deadline)
            {
                boosts.insert((i, j), files.len());
            }
        }
    });
    boosts
}

/// Annotates `MergeCandidate::Clean` items in `items` with read-only 1-hop
/// DevMap blast-cone verdicts after all textual `git merge-tree` checks have
/// completed.
///
/// For each clean pair `(a_head, b_head)`:
/// 1. Resolves the pairwise merge base via `git merge-base <a_head> <b_head>`.
/// 2. Computes each side's changed paths relative to that merge base via
///    `git diff-tree -r --name-only -z <merge_base> <head>`.
/// 3. Skips ineligible pairs (`None`) where either side changed no files or
///    both sides touched a common file, while surfacing merge-base / diff-tree
///    failures as `Some(SemanticVerdict::Unknown { .. })`.
/// 4. Compares 1-hop blast cones on a single pinned DevMap graph whose
///    `indexed_head` matches the pair's merge base.
pub(crate) fn annotate_clean_pairs(repo: &Path, items: &mut [PairVerdict]) {
    let has_clean = items
        .iter()
        .any(|item| matches!(item.verdict, MergeCandidate::Clean { .. }));
    if !has_clean {
        return;
    }

    let now = Instant::now();
    let deadline = now.checked_add(effective_total_budget()).unwrap_or(now);

    let repo_str = repo.to_string_lossy();
    let mut merge_base_cache: HashMap<(String, String), Result<String, String>> = HashMap::new();
    let mut diff_cache: HashMap<(String, String), Result<HashSet<String>, String>> = HashMap::new();

    match with_pinned_blast_graph(&repo_str, |pinned| {
        let mut blast_cache: HashMap<String, Result<HashSet<String>, String>> = HashMap::new();
        for item in items.iter_mut() {
            if !matches!(item.verdict, MergeCandidate::Clean { .. }) {
                continue;
            }
            item.semantic = evaluate_clean_item(
                repo,
                &item.a_head,
                &item.b_head,
                Ok(pinned),
                &mut merge_base_cache,
                &mut diff_cache,
                &mut blast_cache,
                deadline,
            );
        }
    }) {
        Ok(()) => {}
        Err(devmap_err) => {
            let mut blast_cache: HashMap<String, Result<HashSet<String>, String>> = HashMap::new();
            for item in items.iter_mut() {
                if !matches!(item.verdict, MergeCandidate::Clean { .. }) {
                    continue;
                }
                item.semantic = evaluate_clean_item(
                    repo,
                    &item.a_head,
                    &item.b_head,
                    Err(&devmap_err),
                    &mut merge_base_cache,
                    &mut diff_cache,
                    &mut blast_cache,
                    deadline,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn evaluate_clean_item(
    repo: &Path,
    a_head: &str,
    b_head: &str,
    pinned: Result<&PinnedBlastGraph<'_>, &str>,
    merge_base_cache: &mut HashMap<(String, String), Result<String, String>>,
    diff_cache: &mut HashMap<(String, String), Result<HashSet<String>, String>>,
    blast_cache: &mut HashMap<String, Result<HashSet<String>, String>>,
    deadline: Instant,
) -> Option<SemanticVerdict> {
    if Instant::now() >= deadline {
        return Some(SemanticVerdict::Unknown {
            reason: "semantic pre-filter budget exceeded".into(),
        });
    }

    let merge_base =
        match resolve_merge_base_cached(repo, a_head, b_head, merge_base_cache, deadline) {
            Ok(oid) => oid,
            Err(reason) => return Some(SemanticVerdict::Unknown { reason }),
        };

    let a_files = match diff_paths_from_base_cached(repo, &merge_base, a_head, diff_cache, deadline)
    {
        Ok(files) => files,
        Err(reason) => return Some(SemanticVerdict::Unknown { reason }),
    };
    let b_files = match diff_paths_from_base_cached(repo, &merge_base, b_head, diff_cache, deadline)
    {
        Ok(files) => files,
        Err(reason) => return Some(SemanticVerdict::Unknown { reason }),
    };

    if a_files.is_empty() || b_files.is_empty() || !a_files.is_disjoint(&b_files) {
        return None;
    }

    let pinned = match pinned {
        Ok(graph) => graph,
        Err(reason) => {
            return Some(SemanticVerdict::Unknown {
                reason: reason.to_string(),
            });
        }
    };

    if pinned.indexed_head() != merge_base {
        return Some(SemanticVerdict::Unknown {
            reason: format!(
                "stale DevMap index: indexed at {} but pair merge-base is {}",
                pinned.indexed_head(),
                merge_base
            ),
        });
    }

    match blast_cone_overlap_pinned(pinned, blast_cache, &a_files, &b_files, deadline) {
        BlastConeOutcome::Disjoint => Some(SemanticVerdict::VerifiedClean {
            pruned_by_blast_cone: true,
        }),
        BlastConeOutcome::Overlap(blast_overlap_files) => Some(SemanticVerdict::SuspectedOverlap {
            blast_overlap_files,
        }),
        BlastConeOutcome::Unavailable(reason) => Some(SemanticVerdict::Unknown { reason }),
    }
}

fn resolve_merge_base_cached(
    repo: &Path,
    a_head: &str,
    b_head: &str,
    cache: &mut HashMap<(String, String), Result<String, String>>,
    deadline: Instant,
) -> Result<String, String> {
    let key = if a_head <= b_head {
        (a_head.to_string(), b_head.to_string())
    } else {
        (b_head.to_string(), a_head.to_string())
    };
    if let Some(cached) = cache.get(&key) {
        return cached.clone();
    }
    let result = resolve_merge_base(repo, a_head, b_head, deadline);
    cache.insert(key, result.clone());
    result
}

fn resolve_merge_base(
    repo: &Path,
    a_head: &str,
    b_head: &str,
    deadline: Instant,
) -> Result<String, String> {
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .min(GIT_HELPER_TIMEOUT);
    if remaining.is_zero() {
        return Err("semantic pre-filter budget exceeded before git merge-base".into());
    }
    let run =
        git_captured_with_stdin_timeout(repo, &["merge-base", a_head, b_head], b"", remaining)
            .map_err(|e| format!("failed to resolve pairwise merge base: {}", e.message()))?;
    if !run.success || run.incomplete.is_some() {
        let stderr = String::from_utf8_lossy(&run.stderr);
        return Err(format!(
            "failed to resolve pairwise merge base (exit {}): {}",
            run.status_code,
            stderr.trim()
        ));
    }
    let oid = String::from_utf8_lossy(&run.stdout).trim().to_string();
    if !crate::engine::git_writer::is_full_oid(&oid) {
        return Err(format!(
            "git merge-base returned unexpected object id: {oid:?}"
        ));
    }
    Ok(oid)
}

fn diff_paths_from_base_cached(
    repo: &Path,
    base_oid: &str,
    head_oid: &str,
    cache: &mut HashMap<(String, String), Result<HashSet<String>, String>>,
    deadline: Instant,
) -> Result<HashSet<String>, String> {
    if base_oid == head_oid {
        return Ok(HashSet::new());
    }
    let key = (base_oid.to_string(), head_oid.to_string());
    if let Some(cached) = cache.get(&key) {
        return cached.clone();
    }
    let result = diff_paths_from_base(repo, base_oid, head_oid, deadline);
    cache.insert(key, result.clone());
    result
}

fn diff_paths_from_base(
    repo: &Path,
    base_oid: &str,
    head_oid: &str,
    deadline: Instant,
) -> Result<HashSet<String>, String> {
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .min(GIT_HELPER_TIMEOUT);
    if remaining.is_zero() {
        return Err("semantic pre-filter budget exceeded before git diff-tree".into());
    }
    let run = git_captured_with_stdin_timeout(
        repo,
        &["diff-tree", "-r", "--name-only", "-z", base_oid, head_oid],
        b"",
        remaining,
    )
    .map_err(|e| {
        format!(
            "failed to collect changed paths from merge base: {}",
            e.message()
        )
    })?;
    if !run.success || run.incomplete.is_some() {
        let stderr = String::from_utf8_lossy(&run.stderr);
        return Err(format!(
            "failed to collect changed paths from merge base (exit {}): {}",
            run.status_code,
            stderr.trim()
        ));
    }
    let mut paths = HashSet::new();
    for token in run.stdout.split(|&b| b == 0) {
        if token.is_empty() {
            continue;
        }
        if paths.len() >= MAX_PAIR_DIFF_PATHS {
            return Err(format!(
                "changed paths from merge base exceeded cap ({MAX_PAIR_DIFF_PATHS})"
            ));
        }
        paths.insert(String::from_utf8_lossy(token).into_owned());
    }
    Ok(paths)
}

fn blast_cone_overlap_pinned(
    pinned: &PinnedBlastGraph<'_>,
    cache: &mut HashMap<String, Result<HashSet<String>, String>>,
    a_files: &HashSet<String>,
    b_files: &HashSet<String>,
    deadline: Instant,
) -> BlastConeOutcome {
    let cone_a = match cone_for_files_pinned(pinned, cache, a_files, deadline) {
        Ok(cone) => cone,
        Err(reason) => return BlastConeOutcome::Unavailable(reason),
    };
    let cone_b = match cone_for_files_pinned(pinned, cache, b_files, deadline) {
        Ok(cone) => cone,
        Err(reason) => return BlastConeOutcome::Unavailable(reason),
    };
    let (small, large) = if cone_a.len() <= cone_b.len() {
        (&cone_a, &cone_b)
    } else {
        (&cone_b, &cone_a)
    };
    let mut overlap: Vec<String> = small
        .iter()
        .filter(|path| large.contains(*path))
        .cloned()
        .collect();
    overlap.sort();
    if overlap.is_empty() {
        BlastConeOutcome::Disjoint
    } else {
        BlastConeOutcome::Overlap(overlap)
    }
}

fn cone_for_files_pinned(
    pinned: &PinnedBlastGraph<'_>,
    cache: &mut HashMap<String, Result<HashSet<String>, String>>,
    files: &HashSet<String>,
    deadline: Instant,
) -> Result<HashSet<String>, String> {
    let mut sorted: Vec<&String> = files.iter().collect();
    sorted.sort();
    if sorted.len() > MAX_BLAST_SEED_FILES {
        return Err(format!(
            "lane modified {} files, exceeding blast-cone seed cap ({MAX_BLAST_SEED_FILES})",
            sorted.len()
        ));
    }
    let mut cone = HashSet::new();
    for path in sorted {
        if let Some(cached) = cache.get(path.as_str()) {
            let entry = cached.clone()?;
            cone.extend(entry);
            continue;
        }
        if Instant::now() >= deadline {
            return Err("semantic blast-cone budget exceeded".into());
        }
        let result = query_blast_1hop_pinned(pinned, path);
        cache.insert(path.clone(), result.clone());
        let entry = result?;
        cone.extend(entry);
    }
    Ok(cone)
}

fn query_blast_1hop_pinned(
    pinned: &PinnedBlastGraph<'_>,
    path: &str,
) -> Result<HashSet<String>, String> {
    let payload = pinned.blast_file_1hop(path);
    if !payload.response.available {
        return Err(payload
            .response
            .reason
            .unwrap_or_else(|| "DevMap blast index unavailable".into()));
    }
    let mut files = HashSet::new();
    files.insert(path.to_string());
    for f in payload.files {
        files.insert(f.path);
    }
    for sym in payload.impacted {
        files.insert(sym.file_path);
    }
    Ok(files)
}

#[cfg(test)]
pub(crate) mod test_hooks {
    use super::*;
    use std::cell::RefCell;

    thread_local! {
        static ENABLED_OVERRIDE: RefCell<Option<bool>> = const { RefCell::new(None) };
        static TOTAL_BUDGET_OVERRIDE: RefCell<Option<Duration>> = const { RefCell::new(None) };
        static RANKING_BUDGET_OVERRIDE: RefCell<Option<Duration>> = const { RefCell::new(None) };
    }

    pub(crate) fn enabled_override() -> Option<bool> {
        ENABLED_OVERRIDE.with(|c| *c.borrow())
    }

    pub(crate) fn total_budget_override() -> Option<Duration> {
        TOTAL_BUDGET_OVERRIDE.with(|c| *c.borrow())
    }

    pub(crate) fn ranking_budget_override() -> Option<Duration> {
        RANKING_BUDGET_OVERRIDE.with(|c| *c.borrow())
    }

    pub(crate) fn with_oracle_enabled<T>(enabled: bool, f: impl FnOnce() -> T) -> T {
        let prev = ENABLED_OVERRIDE.with(|c| c.replace(Some(enabled)));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        ENABLED_OVERRIDE.with(|c| c.replace(prev));
        match result {
            Ok(v) => v,
            Err(p) => std::panic::resume_unwind(p),
        }
    }

    pub(crate) fn with_budgets<T>(
        total: Option<Duration>,
        ranking: Option<Duration>,
        f: impl FnOnce() -> T,
    ) -> T {
        let prev_total = TOTAL_BUDGET_OVERRIDE.with(|c| c.replace(total));
        let prev_ranking = RANKING_BUDGET_OVERRIDE.with(|c| c.replace(ranking));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        TOTAL_BUDGET_OVERRIDE.with(|c| c.replace(prev_total));
        RANKING_BUDGET_OVERRIDE.with(|c| c.replace(prev_ranking));
        match result {
            Ok(v) => v,
            Err(p) => std::panic::resume_unwind(p),
        }
    }
}
