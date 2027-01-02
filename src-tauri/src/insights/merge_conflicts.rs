// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Would the lanes' committed work merge? The pairwise `merge-tree` read behind
//! `gitpulse_merge_conflicts`.
//!
//! Collision detection reads `git status`, so a lane's files leave every scan
//! the moment it commits, which is the normal end state of a lane. This asks
//! the question that survives a commit: for each pair of checkouts, would the
//! two HEAD commits merge, and if not, in which paths. The merge is computed by
//! [`crate::engine::object_quarantine`], which writes its objects to a
//! scratch directory that is deleted afterwards, so the read leaves the
//! repository's object database as it found it.
//!
//! Three states per pair, and the third is not a flavour of the first: a pair
//! whose merge could not be computed is `unknown` with its reason, never
//! `clean`.

use crate::engine::git_cli::git_captured_with_stdin_timeout;
use crate::engine::git_reader::default_base;
use crate::engine::object_quarantine::{
    refuse_partial_clone, MergeCandidate, MergeTreeStream, ObjectQuarantine,
};
use crate::engine::validate_repo_git_safe;
use crate::engine::worktree::{self, WorktreeInfo};
use crate::insights::remote_lanes::{self, Lane, RemoteBranch, RemoteBranches};
use crate::lru_map::LruMap;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// Maximum number of `(oid_a, oid_b)` pairwise merge verdicts held in memory:
/// two calls' worth, so a second repository does not push out the first.
const MERGE_VERDICT_CACHE_CAP: usize = 2 * DEFAULT_FLEET_MERGE_PAIRS;

/// Most conflicted paths a remembered verdict carries. A longer one is worked out
/// again, so that the cache stays within some tens of megabytes.
const MAX_CACHED_PATHS: usize = 50;

/// Bounded, thread-safe LRU cache keyed by canonical `(min(oid_a, oid_b), max(oid_a, oid_b))`,
/// the first prefixed with the digest of [`merge_settings`].
/// Stores only deterministic `Clean` and `Conflict` outcomes; `Unknown` is never cached.
static MERGE_VERDICT_CACHE: OnceLock<Mutex<LruMap<(String, String), MergeCandidate>>> =
    OnceLock::new();

#[cfg(test)]
static MERGE_TREE_EXECUTIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Counts one git process or stream step that merged something.
#[cfg(test)]
pub(super) fn note_merge_tree_execution() {
    MERGE_TREE_EXECUTIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

fn merge_verdict_cache() -> &'static Mutex<LruMap<(String, String), MergeCandidate>> {
    MERGE_VERDICT_CACHE.get_or_init(|| Mutex::new(LruMap::new(MERGE_VERDICT_CACHE_CAP)))
}

fn cached_verdict(key: &(String, String)) -> Option<MergeCandidate> {
    let mut guard = merge_verdict_cache().lock().ok()?;
    guard.get(key).cloned()
}

fn store_cached_verdict(key: (String, String), verdict: &MergeCandidate) {
    let keep = match verdict {
        MergeCandidate::Clean { .. } => true,
        MergeCandidate::Conflict { paths, .. } => paths.len() <= MAX_CACHED_PATHS,
        MergeCandidate::Unknown { .. } => false,
    };
    if keep {
        if let Ok(mut guard) = merge_verdict_cache().lock() {
            guard.insert(key, verdict.clone());
        }
    }
}

/// Most pairs one call merges whole, for the reads that merge every pair they
/// look at. Past this they say so and report the totals.
pub const MAX_MERGE_PAIRS: usize = 1024;

/// Default of `fleet_limits.max_merge_pairs`, the cap of this read: every pair
/// of [`MAX_MERGE_WORKTREES`] checkouts. [`super::merge_matrix`] answers most of
/// them without a merge each, so it is above what [`MAX_MERGE_PAIRS`] allows the
/// reads that merge every pair.
pub(crate) const DEFAULT_FLEET_MERGE_PAIRS: usize =
    MAX_MERGE_WORKTREES * (MAX_MERGE_WORKTREES - 1) / 2;

/// The reason given for a pair the clock left no time to begin.
const NOT_TRIED: &str = "the deadline passed before a merge of this pair was begun";

/// Most git streams one call merges whole pairs with at a time.
const MERGE_STREAMS: usize = 4;

/// Most worktrees one call considers by default (configurable via
/// `fleet_limits.max_merge_worktrees`), aligned with the snapshot cap.
pub(crate) const MAX_MERGE_WORKTREES: usize = 128;

/// Wall-clock for the whole call.
const TOTAL_BUDGET: Duration = Duration::from_secs(25);
/// Wall-clock for one pair in the reads of committed divergence.
const PAIR_BUDGET: Duration = Duration::from_secs(5);

/// Cap per lane for `diff-tree --name-only` path sets used to pre-filter and
/// rank likely conflicts. Any lane exceeding this cap is marked unfilterable
/// and verified explicitly via ODB `git merge-tree`.
const MAX_DIFF_PATHS_PER_LANE: usize = 2048;

/// Cap on commits inspected by the batched `rev-list --parents` common-base
/// verification walk. If reached, the walk falls back fail-closed to explicit
/// ODB verification.
const MAX_REV_LIST_COMMITS: usize = 4096;

/// Cap on time spent computing the `diff-tree` / `rev-list` pre-filter.
const DIFF_TREE_HEURISTIC_BUDGET: Duration = Duration::from_secs(2);

/// One pair of checkouts and what merging their HEADs would do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PairVerdict {
    pub a_path: String,
    pub b_path: String,
    pub a_head: String,
    pub b_head: String,
    /// `state` is `conflict` (with `paths` and `paths_total`) or `unknown` (with
    /// `reason`).
    pub verdict: MergeCandidate,
}

/// What `gitpulse_merge_conflicts` returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MergeConflicts {
    /// False when the answer is incomplete or unavailable: past the pair cap,
    /// a partial clone, a listing that failed. `error` says why. A true `ok`
    /// means every pair counted in `pairs_total` was either merged or proven
    /// path-disjoint relative to a verified common base (`disjoint_skipped`).
    pub ok: bool,
    pub error: String,
    /// Checkouts with a HEAD that were considered.
    pub worktrees: u32,
    /// Pairs of those whose HEADs differ: the pairs a merge can say anything
    /// about.
    pub pairs_total: u32,
    /// How many of those were looked at: `clean`, `conflict` and `unknown` add up
    /// to it.
    pub pairs_checked: u32,
    /// How many of `unknown` no merge was begun for: time ran out first.
    pub not_tried: u32,
    /// Distinct-HEAD pairs proven path-disjoint relative to a verified common
    /// base commit and therefore skipped before ODB `git merge-tree`.
    pub disjoint_skipped: u32,
    /// Pairs of checkouts on the very same commit, which need no merge.
    pub same_head_pairs: u32,
    pub clean: u32,
    pub conflict: u32,
    pub unknown: u32,
    /// True when `pairs_checked + disjoint_skipped < pairs_total`, or the
    /// listing was cut at the worktree cap: `items` and the counts are a floor,
    /// not the whole.
    pub truncated: bool,
    /// The pairs that conflict and the ones that are unknown, most important
    /// first. Clean pairs are only counted: a hundred checkouts make thousands
    /// of them. So a pair that is not here merges cleanly only if `truncated` is
    /// false.
    pub items: Vec<PairVerdict>,
    /// The branches other clones pushed that were compared as lanes, how many
    /// were left out, and the age of the fetch they stand on. Absent when the
    /// caller chose the lanes itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_branches: Option<RemoteBranches>,
}

impl MergeConflicts {
    fn failed(error: String) -> Self {
        Self {
            ok: false,
            error,
            worktrees: 0,
            pairs_total: 0,
            pairs_checked: 0,
            not_tried: 0,
            disjoint_skipped: 0,
            same_head_pairs: 0,
            clean: 0,
            conflict: 0,
            unknown: 0,
            truncated: false,
            items: Vec::new(),
            remote_branches: None,
        }
    }
}

/// Every pair of the repository's checkouts, merged in a quarantine.
pub fn merge_conflicts(repo_path: &str) -> MergeConflicts {
    merge_conflicts_within(
        repo_path,
        crate::tool_config::fleet_limits().max_merge_pairs,
        TOTAL_BUDGET,
    )
}

/// [`merge_conflicts`] with the pair cap and the wall-clock as arguments, so
/// the cap and the deadline are reachable in a test without sixty-five
/// worktrees or a minute of waiting.
pub(crate) fn merge_conflicts_within(
    repo_path: &str,
    max_pairs: usize,
    budget: Duration,
) -> MergeConflicts {
    let repo = match validate_repo_git_safe(repo_path) {
        Ok(repo) => repo,
        Err(error) => return MergeConflicts::failed(error.into_message()),
    };
    let mut listing = match worktree::list_worktrees_lite(repo_path) {
        Ok(listing) => listing,
        Err(error) => return MergeConflicts::failed(error.into_message()),
    };
    listing.extend(discover_pr_ref_lanes(&repo));
    // After every checkout and pull request, and only as many as leave those
    // their pairs: a pushed branch must not be why two checkouts here go
    // unanswered.
    let room = remote_lane_room(
        listing.len(),
        crate::tool_config::fleet_limits().max_merge_worktrees,
        max_pairs,
    );
    let lanes: Vec<Lane<'_>> = listing.iter().map(Lane::from).collect();
    let remote = remote_lanes::remote_branches(&repo, &lanes, room, budget);
    listing.extend(remote.items.iter().map(RemoteBranch::as_lane));
    let refs: Vec<&WorktreeInfo> = listing.iter().collect();
    let mut read = merge_conflicts_from_lanes(&repo, &refs, None, max_pairs, budget);
    read.remote_branches = Some(remote);
    read
}

/// Whether `lane` is a branch another clone pushed ([`remote_lanes`]), and not a
/// checkout or a pull request here.
fn is_remote_lane(lane: &WorktreeInfo) -> bool {
    lane.path.starts_with("refs/remotes/")
        && !lane
            .path
            .starts_with(crate::github::orchestrate::LEGACY_PR_REF_PREFIX)
}

/// How many more lanes fit beside `lanes` without passing the lane cap or
/// making more than `max_pairs` pairs.
fn remote_lane_room(lanes: usize, max_lanes: usize, max_pairs: usize) -> usize {
    (lanes + 1..=max_lanes)
        .take_while(|n| n * (n - 1) / 2 <= max_pairs)
        .count()
}

/// Discovers locally fetched PR refs (`refs/waylode/pr/*/head` and
/// `refs/remotes/pr/*`) as optional read-only lanes for conflict radar scans:
/// newest first, since a call considers only so many lanes, and without those
/// the default branch already contains, here or as last fetched.
fn discover_pr_ref_lanes(repo: &Path) -> Vec<WorktreeInfo> {
    let default = default_base(repo);
    let base = default.base.as_ref().map(|(_, oid)| oid.as_str());
    let bases: Vec<&str> = base
        .into_iter()
        .chain(default.remote_head.as_deref())
        .collect();
    let found = crate::github::orchestrate::discover_unmerged_pr_refs(repo, &bases)
        // A base that no longer resolves must not hide every PR.
        .or_else(|_| crate::github::orchestrate::discover_local_pr_refs(repo));
    let Ok(pr_refs) = found else {
        return Vec::new();
    };
    pr_refs
        .into_iter()
        .rev()
        .map(|(pr_num, (ref_name, oid))| WorktreeInfo {
            path: ref_name.clone(),
            name: format!("pr-{pr_num}"),
            head: oid,
            branch: Some(ref_name),
            is_bare: false,
            is_detached: false,
            is_main: false,
            is_locked: false,
            lock_reason: None,
            is_prunable: false,
            prunable_reason: None,
            dirty_files: None,
            diff_stat: None,
            main_divergence: None,
            active_routes: Vec::new(),
            scan_note: None,
            status_read: worktree::StatusRead::NotRead,
        })
        .collect()
}

/// Computes pairwise committed merge conflicts across `lanes` inside `repo`.
/// The pairs left after the filter below go to [`verdicts`].
///
/// Builds a changed-file inverted index from one batched `git diff-tree`
/// relative to a verified common base commit (`git rev-list --parents`),
/// skipping only pairs proven path-disjoint (counted in `disjoint_skipped`).
/// Prioritizes pairs with the highest changed-file overlap ahead of
/// `(default_base, lane_i)` pairs and active/dirty lanes, with deterministic
/// `(i, j)` tie-breaking, so likely-conflicting pairs consume `max_pairs` first.
/// Pairs with a branch another clone pushed come after every other, and what those
/// branches hold never decides whether the filter works for the rest.
/// Lanes that exceed `MAX_DIFF_PATHS_PER_LANE`, do not share the verified
/// common base (for example, stacked or rebased branches), or whose `diff-tree`
/// fails/times out are conservatively marked unfilterable and checked. Skipped-due-to-cap pairs are never marked `Clean`;
/// `truncated` is set when `pairs_checked + disjoint_skipped < pairs_total` or
/// `lanes.len() > max_merge_worktrees`.
pub fn merge_conflicts_from_lanes(
    repo: &Path,
    lanes: &[&WorktreeInfo],
    active_paths: Option<&HashSet<String>>,
    max_pairs: usize,
    budget: Duration,
) -> MergeConflicts {
    merge_conflicts_around(repo, lanes, None, active_paths, max_pairs, budget)
}

/// [`merge_conflicts_from_lanes`] of only the pairs with a lane whose path is in
/// `around`, when it is given: a caller that will read no other pair must not wait
/// for them. Pairs left out this way are in none of the counts.
pub(crate) fn merge_conflicts_around(
    repo: &Path,
    lanes: &[&WorktreeInfo],
    around: Option<&HashSet<String>>,
    active_paths: Option<&HashSet<String>>,
    max_pairs: usize,
    budget: Duration,
) -> MergeConflicts {
    let wanted = |a: &WorktreeInfo, b: &WorktreeInfo| {
        around.is_none_or(|paths| paths.contains(&a.path) || paths.contains(&b.path))
    };
    let started = Instant::now();
    let overall = started.checked_add(budget).unwrap_or(started);
    // Told once for the call: a merge in a partial clone would make git fetch
    // blobs, and every pair would say so separately.
    if let Err(reason) = refuse_partial_clone(repo) {
        return MergeConflicts::failed(reason.into_message());
    }
    let max_merge_worktrees = crate::tool_config::fleet_limits().max_merge_worktrees;
    let cut_listing = lanes.len() > max_merge_worktrees;
    let valid_lanes: Vec<&WorktreeInfo> = lanes
        .iter()
        .copied()
        .take(max_merge_worktrees)
        .filter(|info| !info.is_bare && crate::engine::git_writer::is_full_oid(&info.head))
        .collect();

    let mut out = MergeConflicts::failed(String::new());
    out.ok = true;
    out.worktrees = valid_lanes.len() as u32;
    let mut pairs_total: u32 = 0;
    for (index, a) in valid_lanes.iter().enumerate() {
        for b in &valid_lanes[index + 1..] {
            if !wanted(a, b) {
                continue;
            }
            if a.head == b.head {
                out.same_head_pairs += 1;
            } else {
                pairs_total += 1;
            }
        }
    }
    out.pairs_total = pairs_total;

    let base = default_base(repo).base;
    let base_oid = base.as_ref().map(|(_, oid)| oid.as_str()).or_else(|| {
        valid_lanes
            .iter()
            .find(|w| w.is_main)
            .map(|w| w.head.as_str())
    });

    let Candidates {
        mut pairs,
        changed_by_head,
        spent_elsewhere,
    } = if pairs_total > 0 {
        build_candidate_pairs(repo, &valid_lanes, base_oid, overall)
    } else {
        Candidates::default()
    };
    pairs.retain(|&(a, b)| wanted(valid_lanes[a], valid_lanes[b]));
    let candidate_total = pairs.len();
    out.disjoint_skipped = out.pairs_total.saturating_sub(candidate_total as u32);

    // What reading the branches other clones pushed took (at most twice
    // `DIFF_TREE_HEURISTIC_BUDGET`) is given back to the pairs of this clone.
    let of_this_clone = overall.checked_add(spent_elsewhere).unwrap_or(overall);
    if !pairs.is_empty() && max_pairs > 0 && Instant::now() < of_this_clone {
        prioritize_pairs(
            &valid_lanes,
            base.as_ref(),
            active_paths,
            &changed_by_head,
            &mut pairs,
        );
    }

    let selected: Vec<(usize, usize)> = pairs.into_iter().take(max_pairs).collect();
    // Answered on their own: a pair with a branch another clone pushed gets the
    // time the pairs of this clone leave.
    let here = selected
        .iter()
        .take_while(|&&(a, b)| !is_remote_lane(valid_lanes[a]) && !is_remote_lane(valid_lanes[b]))
        .count();
    let (here, elsewhere) = selected.split_at(here);
    for (part, until) in [(here, of_this_clone), (elsewhere, overall)] {
        if part.is_empty() {
            continue;
        }
        let heads: Vec<(&str, &str)> = part
            .iter()
            .map(|&(a, b)| (valid_lanes[a].head.as_str(), valid_lanes[b].head.as_str()))
            .collect();
        for (&(a, b), verdict) in part.iter().zip(verdicts(repo, &heads, until)) {
            record_verdict(&mut out, valid_lanes[a], valid_lanes[b], verdict);
        }
    }
    out.pairs_checked = out.clean + out.conflict + out.unknown;
    let capped = (out.pairs_checked as usize) < candidate_total;
    out.truncated = capped || cut_listing;
    if capped {
        out.ok = false;
        out.error = format!(
            "{candidate_total} candidate pairs (of {} total, {} disjoint skipped) exceed the cap of \
             {max_pairs}: only the first {} were merged, so the counts are a floor",
            out.pairs_total, out.disjoint_skipped, out.pairs_checked
        );
    } else if cut_listing {
        out.ok = false;
        out.error = format!(
            "the repository has {} worktrees and only the first {max_merge_worktrees} were considered",
            lanes.len()
        );
    } else if out.unknown > 0 {
        // `ok` is true only when every checked pair was merged to a clean or
        // conflicting answer. When every unknown pair is the spawn gate
        // deferring under load, the error is made of those sentences alone, so
        // `insights::mark_deferrals` adds `deferred` and `retry_after_ms`;
        // any other reason keeps its own words and is never made retryable.
        let mut reasons: Vec<&str> = Vec::new();
        for item in &out.items {
            if let MergeCandidate::Unknown { reason } = &item.verdict {
                if !reasons.contains(&reason.as_str()) {
                    reasons.push(reason);
                }
            }
        }
        out.ok = false;
        out.error = if reasons
            .iter()
            .all(|reason| crate::engine::process::is_deferred_under_load(reason))
        {
            reasons
                .iter()
                .take(3)
                .copied()
                .collect::<Vec<_>>()
                .join("; ")
        } else {
            format!(
                "{} of {} pairs could not be merged (unknown), {} of them never tried: {}",
                out.unknown,
                out.pairs_checked,
                out.not_tried,
                reasons.first().copied().unwrap_or_default()
            )
        };
    }
    out
}

/// The verdict of each pair of commit names, in order: from memory, then from
/// [`super::merge_matrix`] when there are enough of them, then from git merging
/// the pair whole.
fn verdicts(repo: &Path, pairs: &[(&str, &str)], overall: Instant) -> Vec<MergeCandidate> {
    // With nothing to vouch for what was remembered, nothing is recalled.
    let settings = merge_settings(repo, overall);
    // Which side is which is part of the question: with some renames git names
    // other paths when the two are turned round.
    let key = |(a, b): (&str, &str)| {
        let digest = &settings.as_ref()?.digest;
        Some((format!("{digest} {a}"), b.to_string()))
    };
    let mut found: Vec<Option<MergeCandidate>> = pairs
        .iter()
        .map(|&pair| {
            (Instant::now() < overall)
                .then(|| cached_verdict(&key(pair)?))
                .flatten()
        })
        .collect();
    let missing = |found: &[Option<MergeCandidate>]| -> Vec<usize> {
        (0..found.len()).filter(|&at| found[at].is_none()).collect()
    };

    let mut deferred = None;
    let open = missing(&found);
    if open.len() >= super::merge_matrix::MIN_PAIRS && Instant::now() < overall {
        let asked: Vec<(&str, &str)> = open.iter().map(|&at| pairs[at]).collect();
        match super::merge_matrix::answer(repo, &asked, overall) {
            Ok(answers) => {
                for (at, verdict) in open.into_iter().zip(answers) {
                    found[at] = verdict;
                }
            }
            // Git is asked about every pair instead, and its own failure is what
            // the caller hears, unless there is no time left to ask.
            Err(reason) => {
                deferred = Some(reason)
                    .filter(|reason| crate::engine::process::is_deferred_under_load(reason));
            }
        }
    }

    let open = missing(&found);
    let merged = merge_whole_pairs(repo, pairs, &open, overall);
    let mut keep = vec![true; pairs.len()];
    for (at, mut verdict) in open.into_iter().zip(merged) {
        if let (MergeCandidate::Unknown { reason }, Some(deferral)) = (&mut verdict, &deferred) {
            if reason == NOT_TRIED {
                reason.clone_from(deferral);
            }
        }
        found[at] = Some(verdict);
        keep[at] = settings
            .as_ref()
            .is_some_and(|settings| settings.keeps_whole_merge(pairs[at]));
    }
    pairs
        .iter()
        .zip(found)
        .zip(keep)
        .map(|((&pair, verdict), keep)| {
            let verdict = verdict.unwrap_or_else(|| MergeCandidate::Unknown {
                reason: NOT_TRIED.to_string(),
            });
            if let Some(key) = key(pair).filter(|_| keep) {
                store_cached_verdict(key, &verdict);
            }
            verdict
        })
        .collect()
}

/// What besides two commits decides their merge.
struct MergeSettings {
    /// Of the settings, and of every attributes file a merge reads.
    digest: String,
    /// Whether a merge driver is set, or files are rewritten before they are merged.
    /// The programs that do it may change, so nothing they may have had a say in is
    /// remembered.
    runs_programs: bool,
    /// Whether each tree met so far has a submodule anywhere below it.
    submodules: std::cell::RefCell<HashMap<gix::ObjectId, bool>>,
    repo: gix::Repository,
}

impl MergeSettings {
    /// Whether what git says of a pair it merged whole can be remembered. Not when a
    /// program may have run, nor when a side has submodules, whose merge hangs on
    /// which of their commits have been fetched. The pairs
    /// [`super::merge_matrix`] answers involve neither.
    fn keeps_whole_merge(&self, (a, b): (&str, &str)) -> bool {
        !self.runs_programs && !self.may_have_submodules(a) && !self.may_have_submodules(b)
    }

    /// Whether a commit has a submodule, or cannot be read.
    fn may_have_submodules(&self, commit: &str) -> bool {
        let root = || {
            let id = gix::ObjectId::from_hex(commit.as_bytes()).ok()?;
            let commit = self.repo.find_commit(id).ok()?;
            Some(commit.tree_id().ok()?.detach())
        };
        root().is_none_or(|root| self.tree_may_have_submodules(root, 0))
    }

    fn tree_may_have_submodules(&self, id: gix::ObjectId, depth: usize) -> bool {
        const MAX_DEPTH: usize = 512;
        if let Some(known) = self.submodules.borrow().get(&id) {
            return *known;
        }
        let look = || {
            let tree = self.repo.find_tree(id).ok()?;
            let mut below = Vec::new();
            for entry in tree.iter() {
                let entry = entry.ok()?;
                if entry.mode().is_commit() {
                    return Some(true);
                }
                if entry.mode().is_tree() {
                    below.push(entry.oid().to_owned());
                }
            }
            let found = |id| self.tree_may_have_submodules(id, depth + 1);
            Some(below.into_iter().any(found))
        };
        let found = depth > MAX_DEPTH || look().unwrap_or(true);
        self.submodules.borrow_mut().insert(id, found);
        found
    }
}

/// [`MergeSettings`] of a checkout, or `None` when something could not be asked or
/// is not covered here, and nothing may be remembered: replaced objects, a bare
/// repository, and a git before 2.42, which does not tell where it looks for
/// attributes. Attributes are looked for beside every file in the index. A file of
/// them in a directory the index does not have, which was never added, is missed.
fn merge_settings(repo: &Path, overall: Instant) -> Option<MergeSettings> {
    use super::merge_matrix::{renormalizes, setting, settings};
    let git = crate::engine::gix_pool::open_repo(repo, "gix merge settings").ok()??;
    if git.workdir().is_none() || crate::engine::gix_pool::has_replacements(&git) {
        return None;
    }
    let common = git.common_dir().to_path_buf();
    let ask = |args: &[&str]| {
        let left = overall.saturating_duration_since(Instant::now());
        let run = git_captured_with_stdin_timeout(repo, args, b"", left).ok()?;
        let run = run.require_complete("git").ok()?;
        run.success.then_some(run.stdout)
    };
    let mut bytes = settings(repo, overall).ok()?;
    let has_driver = bytes.split(|b| *b == 0).any(|entry| {
        let name = entry.split(|b| *b == b'\n').next().unwrap_or_default();
        name.starts_with(b"merge.") && (name.ends_with(b".driver") || name == b"merge.default")
    });
    let runs_programs = has_driver || renormalizes(&bytes);
    let attributes_tree = match setting(&bytes, "attr.tree") {
        Some(name) => {
            let name = format!("{}^{{tree}}", std::str::from_utf8(name).ok()?);
            Some(ask(&["rev-parse", "--verify", "--end-of-options", &name])?)
        }
        None => None,
    };

    // Shallow and grafted histories have other merge bases.
    let mut files = vec![
        common.join("shallow"),
        common.join("info").join("grafts"),
        common.join("info").join("attributes"),
    ];
    let places = ask(&["var", "-l"])?;
    let places = String::from_utf8_lossy(&places);
    let place = |name: &str| {
        places
            .lines()
            .rev()
            .find_map(|line| line.strip_prefix(name))
    };
    // A relative one is git's to find from the repository.
    files.push(repo.join(place("GIT_ATTR_GLOBAL=")?));
    files.extend(place("GIT_ATTR_SYSTEM=").map(|path| repo.join(path)));

    let listing = ask(&["ls-files", "-z"])?;
    let mut directories = std::collections::BTreeSet::from([""]);
    let listing = std::str::from_utf8(&listing).ok()?;
    for path in listing.split_terminator('\0') {
        let mut at = path;
        while let Some((parent, _)) = at.rsplit_once('/') {
            if !directories.insert(parent) {
                break;
            }
            at = parent;
        }
    }
    let beside = |directory: &&str| repo.join(directory).join(".gitattributes");
    files.extend(directories.iter().map(beside));

    bytes.extend(attributes_tree.unwrap_or_default());
    for file in files {
        use std::io::ErrorKind::{NotADirectory, NotFound};
        match std::fs::read(&file) {
            Ok(content) => {
                bytes.push(0);
                bytes.extend_from_slice(file.as_os_str().as_encoded_bytes());
                bytes.push(0);
                bytes.extend_from_slice(content.len().to_string().as_bytes());
                bytes.push(0);
                bytes.extend_from_slice(&content);
            }
            Err(error) if matches!(error.kind(), NotFound | NotADirectory) => {}
            Err(_) => return None,
        }
    }
    let digest = gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, &bytes);
    Some(MergeSettings {
        digest: digest.ok()?.to_string(),
        runs_programs,
        submodules: std::cell::RefCell::default(),
        repo: git,
    })
}

/// Has git merge each of `pairs[open]` whole, a few at a time. One pair may use
/// all the time there is: stopping it early loses the work and the pair, and the
/// other streams go on beside it.
pub(super) fn merge_whole_pairs(
    repo: &Path,
    pairs: &[(&str, &str)],
    open: &[usize],
    overall: Instant,
) -> Vec<MergeCandidate> {
    merge_with_streams(pairs, open, overall, &|| {
        ObjectQuarantine::open_stream(repo, overall).map_err(|err| err.to_string())
    })
}

/// [`merge_whole_pairs`] over streams from `open_stream`. A worker takes a pair
/// only once it holds a stream, so one that is refused leaves the pairs to the
/// others; what is left when none remains has the reason of the first refusal.
fn merge_with_streams(
    pairs: &[(&str, &str)],
    open: &[usize],
    overall: Instant,
    open_stream: &(dyn Fn() -> Result<MergeTreeStream, String> + Sync),
) -> Vec<MergeCandidate> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let refusal: Mutex<Option<String>> = Mutex::new(None);
    let merged: Mutex<Vec<Option<MergeCandidate>>> = Mutex::new(vec![None; open.len()]);
    let work = || {
        let mut held: Option<MergeTreeStream> = None;
        let cancelled = || {
            let request = crate::engine::process::read_cancel::current();
            request.is_some_and(|request| request.is_cancelled())
        };
        while next.load(Ordering::Relaxed) < open.len() && Instant::now() < overall && !cancelled()
        {
            let mut stream = match held.take().map_or_else(open_stream, Ok) {
                Ok(stream) => stream,
                Err(reason) => {
                    let mut refusal = refusal.lock().unwrap_or_else(PoisonError::into_inner);
                    refusal.get_or_insert(reason);
                    return;
                }
            };
            let at = next.fetch_add(1, Ordering::Relaxed);
            let Some(&pair) = open.get(at) else { return };
            #[cfg(test)]
            note_merge_tree_execution();
            let verdict = stream.merge_candidate_until(pairs[pair].0, pairs[pair].1, overall);
            // Where each merge is a process of its own the refusal comes here, not
            // at the opening. Going on would spend the other pairs on more of them.
            if let MergeCandidate::Unknown { reason } = &verdict {
                if crate::engine::process::is_deferred_under_load(reason) {
                    let mut refusal = refusal.lock().unwrap_or_else(PoisonError::into_inner);
                    refusal.get_or_insert_with(|| reason.clone());
                    return;
                }
            }
            merged.lock().unwrap_or_else(PoisonError::into_inner)[at] = Some(verdict);
            held = (!stream.is_spent()).then_some(stream);
        }
    };
    // One slot of this class stays free for whatever else is being asked.
    let streams = crate::engine::process::class_slots()
        .saturating_sub(1)
        .clamp(1, MERGE_STREAMS)
        .min(open.len());
    if streams < 2 {
        work();
    } else {
        let caller = crate::engine::process::read_cancel::CallerScope::capture();
        std::thread::scope(|scope| {
            for _ in 0..streams {
                scope.spawn(|| caller.run(work));
            }
        });
    }
    // Out of time is the reason, unless the host was what took the time.
    let left = refusal
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner)
        .filter(|reason| {
            Instant::now() < overall || crate::engine::process::is_deferred_under_load(reason)
        })
        .unwrap_or_else(|| NOT_TRIED.to_string());
    merged
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner)
        .into_iter()
        .map(|verdict| {
            verdict.unwrap_or_else(|| MergeCandidate::Unknown {
                reason: left.clone(),
            })
        })
        .collect()
}

fn record_verdict(
    out: &mut MergeConflicts,
    a: &WorktreeInfo,
    b: &WorktreeInfo,
    verdict: MergeCandidate,
) {
    match &verdict {
        MergeCandidate::Clean { .. } => {
            out.clean += 1;
            return;
        }
        MergeCandidate::Conflict { .. } => out.conflict += 1,
        MergeCandidate::Unknown { reason } => {
            out.unknown += 1;
            // One the host was too busy for was not begun either.
            let not_begun =
                reason == NOT_TRIED || crate::engine::process::is_deferred_under_load(reason);
            out.not_tried += u32::from(not_begun);
        }
    }
    out.items.push(PairVerdict {
        a_path: a.path.clone(),
        b_path: b.path.clone(),
        a_head: a.head.clone(),
        b_head: b.head.clone(),
        verdict,
    });
}

#[derive(Default)]
struct DiffTreePaths {
    /// Every file path the lane added, removed or changed.
    paths: HashSet<String>,
    /// The subset of `paths` the lane added.
    added: HashSet<String>,
    /// Directories of the base that are gone at the lane's HEAD. Git reads one
    /// as renamed when the lane added its files somewhere else.
    removed_dirs: HashSet<String>,
    hit_cap: bool,
}

/// What [`build_candidate_pairs`] found.
#[derive(Default)]
struct Candidates {
    /// The pairs that are not provably disjoint, as indexes of the lanes.
    pairs: Vec<(usize, usize)>,
    changed_by_head: HashMap<String, DiffTreePaths>,
    /// How long the branches other clones pushed took to read.
    spent_elsewhere: Duration,
}

/// Builds the ODB candidate pair list using a changed-file inverted index over
/// a verified common base commit.
///
/// Only pairs where BOTH lanes are verified to descend exclusively from
/// `base_oid` (no shared intermediate commits with any other distinct lane),
/// where `collect_diff_tree_paths` succeeded and neither lane hit
/// `MAX_DIFF_PATHS_PER_LANE`, and where neither exact changed paths,
/// file/directory prefixes, nor a possible directory rename collide may be
/// skipped as provably disjoint.
///
/// Those three are enough. Git's merge takes a path that only one side changed
/// from that side. A rename has a say only where the other side changed or lost
/// the file that was renamed, or added one of the same new name, which is a
/// shared path; or where it makes a directory count as renamed, which needs the
/// directory gone from the side that renamed it and a file added under it on the
/// other. A file in the way of a directory is a shared prefix. With
/// `merge.renames` or `merge.directoryRenames` set, git does less of this and
/// not more, so a skipped pair stays clean.
fn build_candidate_pairs(
    repo: &Path,
    lanes: &[&WorktreeInfo],
    base_oid: Option<&str>,
    overall: Instant,
) -> Candidates {
    let all_distinct_pairs = || -> Candidates {
        let mut pairs = Vec::new();
        for (i, a) in lanes.iter().enumerate() {
            for (offset, b) in lanes[i + 1..].iter().enumerate() {
                if a.head != b.head {
                    pairs.push((i, i + 1 + offset));
                }
            }
        }
        Candidates {
            pairs,
            ..Candidates::default()
        }
    };

    let Some(base_oid) = base_oid else {
        return all_distinct_pairs();
    };

    let (remote, local): (Vec<&WorktreeInfo>, Vec<&WorktreeInfo>) =
        lanes.iter().copied().partition(|lane| is_remote_lane(lane));
    let Some(mut verified_heads) = verify_common_base_lanes(repo, &local, base_oid, overall) else {
        return all_distinct_pairs();
    };

    let Some(mut changed_by_head) = collect_diff_tree_paths(repo, &local, Some(base_oid), overall)
    else {
        return all_distinct_pairs();
    };
    // A long or huge pushed branch can pass a bound of either read. Then only the
    // pushed branches go unfiltered. One stacked on a checkout shares commits with
    // it, so it is not verified here and pairs with every lane.
    let began = Instant::now();
    if !remote.is_empty() {
        #[cfg(test)]
        std::thread::sleep(READING_ELSEWHERE_TAKES.get());
        let read = verify_common_base_lanes(repo, lanes, base_oid, overall).zip(
            collect_diff_tree_paths(repo, &remote, Some(base_oid), overall),
        );
        if let Some((verified, changed)) = read {
            verified_heads.extend(
                remote
                    .iter()
                    .filter(|lane| verified.contains(&lane.head))
                    .map(|lane| lane.head.clone()),
            );
            changed_by_head.extend(changed);
        }
    }
    let spent_elsewhere = began.elapsed();

    let mut unfilterable: Vec<usize> = Vec::new();
    let mut file_to_lanes: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut ancestor_dir_to_lanes: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut added_dir_to_lanes: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut removed_dir_to_lanes: HashMap<&str, Vec<usize>> = HashMap::new();

    for (idx, lane) in lanes.iter().enumerate() {
        if !verified_heads.contains(lane.head.as_str()) {
            unfilterable.push(idx);
            continue;
        }
        if lane.head == base_oid {
            // Verified common base has an empty diff relative to itself.
            continue;
        }
        if let Some(entry) = changed_by_head.get(lane.head.as_str()) {
            if entry.hit_cap {
                unfilterable.push(idx);
                continue;
            }
            for path in &entry.paths {
                file_to_lanes.entry(path.as_str()).or_default().push(idx);
                let mut prefix = path.as_str();
                while let Some((parent, _)) = prefix.rsplit_once('/') {
                    let list = ancestor_dir_to_lanes.entry(parent).or_default();
                    if list.last().copied() != Some(idx) {
                        list.push(idx);
                    }
                    prefix = parent;
                }
            }
            for path in &entry.added {
                let mut prefix = path.as_str();
                while let Some((parent, _)) = prefix.rsplit_once('/') {
                    let list = added_dir_to_lanes.entry(parent).or_default();
                    if list.last().copied() != Some(idx) {
                        list.push(idx);
                    }
                    prefix = parent;
                }
            }
            // A directory is renamed only if its files went somewhere.
            if !entry.added.is_empty() {
                for dir in &entry.removed_dirs {
                    removed_dir_to_lanes
                        .entry(dir.as_str())
                        .or_default()
                        .push(idx);
                }
            }
        }
    }

    let mut seen: HashSet<(usize, usize)> = HashSet::new();
    let mut emit = |i: usize, j: usize| {
        if i == j {
            return;
        }
        let pair = if i < j { (i, j) } else { (j, i) };
        if lanes[pair.0].head != lanes[pair.1].head {
            seen.insert(pair);
        }
    };

    // Unfilterable lanes conservatively pair with every other distinct-HEAD lane.
    for &u in &unfilterable {
        for v in 0..lanes.len() {
            emit(u, v);
        }
    }

    // Exact path overlaps and file-vs-parent-directory (D/F) conflict candidates.
    for (path, file_lanes) in &file_to_lanes {
        for (pos, &i) in file_lanes.iter().enumerate() {
            for &j in &file_lanes[pos + 1..] {
                emit(i, j);
            }
        }
        if let Some(dir_lanes) = ancestor_dir_to_lanes.get(path) {
            for &i in file_lanes {
                for &j in dir_lanes {
                    emit(i, j);
                }
            }
        }
    }

    // Directory renames: one lane moved `a/` to `b/` and another added `a/new`.
    // They share no path, and git still reports `CONFLICT (file location)`.
    for (dir, renaming) in &removed_dir_to_lanes {
        if let Some(adding) = added_dir_to_lanes.get(dir) {
            for &i in renaming {
                for &j in adding {
                    emit(i, j);
                }
            }
        }
    }

    let mut pairs: Vec<(usize, usize)> = seen.into_iter().collect();
    pairs.sort_unstable();
    Candidates {
        pairs,
        changed_by_head,
        spent_elsewhere,
    }
}

#[cfg(test)]
thread_local! {
    /// How much longer the branches other clones pushed take to read on this thread.
    static READING_ELSEWHERE_TAKES: std::cell::Cell<Duration> =
        const { std::cell::Cell::new(Duration::ZERO) };
}

/// Runs `body` with the branches other clones pushed taking `extra` longer to read.
#[cfg(test)]
pub(super) fn while_reading_elsewhere_takes<T>(extra: Duration, body: impl FnOnce() -> T) -> T {
    READING_ELSEWHERE_TAKES.set(extra);
    let out = body();
    READING_ELSEWHERE_TAKES.set(Duration::ZERO);
    out
}

/// Verifies in one batched `git rev-list --parents` call which distinct lane
/// HEADs descend exclusively from `base_oid` without sharing any intermediate
/// commit with another distinct lane HEAD.
///
/// Any lane that is stacked on another lane, rebased onto a different base,
/// has unrelated history, or exceeds `MAX_REV_LIST_COMMITS` is omitted from
/// the returned set so the caller marks it unfilterable.
fn verify_common_base_lanes(
    repo: &Path,
    lanes: &[&WorktreeInfo],
    base_oid: &str,
    overall: Instant,
) -> Option<HashSet<String>> {
    let remaining = overall
        .saturating_duration_since(Instant::now())
        .min(DIFF_TREE_HEURISTIC_BUDGET);
    if remaining.is_zero() {
        return None;
    }

    let mut unique_heads: Vec<&str> = Vec::new();
    let mut head_seen: HashSet<&str> = HashSet::new();
    for lane in lanes {
        if lane.head != base_oid && head_seen.insert(lane.head.as_str()) {
            unique_heads.push(lane.head.as_str());
        }
    }
    let mut verified: HashSet<String> = HashSet::new();
    verified.insert(base_oid.to_string());
    if unique_heads.is_empty() {
        return Some(verified);
    }

    let mut stdin = String::new();
    for head in &unique_heads {
        stdin.push_str(head);
        stdin.push('\n');
    }
    stdin.push('^');
    stdin.push_str(base_oid);
    stdin.push('\n');

    let max_count_arg = format!("--max-count={MAX_REV_LIST_COMMITS}");
    let args = ["rev-list", "--parents", max_count_arg.as_str(), "--stdin"];
    let run = git_captured_with_stdin_timeout(repo, &args, stdin.as_bytes(), remaining).ok()?;
    if !run.success || run.incomplete.is_some() {
        return None;
    }

    let text = String::from_utf8_lossy(&run.stdout);
    let mut parents_map: HashMap<&str, Vec<&str>> = HashMap::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(commit) = parts.next() else {
            continue;
        };
        let parents: Vec<&str> = parts.collect();
        parents_map.insert(commit, parents);
    }
    if parents_map.len() >= MAX_REV_LIST_COMMITS {
        return None;
    }

    let mut ancestors_by_head: Vec<(&str, HashSet<&str>)> = Vec::new();
    let mut commit_visit_count: HashMap<&str, usize> = HashMap::new();

    for &head in &unique_heads {
        if !parents_map.contains_key(head) {
            // Either an ancestor of `base_oid` or unreachable: cannot prove common base.
            continue;
        }
        let mut stack = vec![head];
        let mut visited: HashSet<&str> = HashSet::new();
        let mut clean = true;
        while let Some(commit) = stack.pop() {
            if !visited.insert(commit) {
                continue;
            }
            let Some(parents) = parents_map.get(commit) else {
                clean = false;
                break;
            };
            if parents.is_empty() {
                // Reached a root commit without passing through `base_oid`.
                clean = false;
                break;
            }
            for &parent in parents {
                if parent == base_oid {
                    continue;
                }
                if parents_map.contains_key(parent) {
                    stack.push(parent);
                } else {
                    // Parent lies outside `^base_oid` (rebased / different base).
                    clean = false;
                    break;
                }
            }
            if !clean {
                break;
            }
        }
        if clean {
            for &commit in &visited {
                *commit_visit_count.entry(commit).or_insert(0) += 1;
            }
            ancestors_by_head.push((head, visited));
        }
    }

    for (head, ancestors) in ancestors_by_head {
        // Every commit between `head` and `base_oid` must belong exclusively to
        // this distinct HEAD; any shared commit means a stacked relationship.
        if ancestors
            .iter()
            .all(|commit| commit_visit_count.get(commit).copied() == Some(1))
        {
            verified.insert(head.to_string());
        }
    }

    Some(verified)
}

fn prioritize_pairs(
    lanes: &[&WorktreeInfo],
    base: Option<&(String, String)>,
    active_paths: Option<&HashSet<String>>,
    changed_by_head: &HashMap<String, DiffTreePaths>,
    pairs: &mut [(usize, usize)],
) {
    let is_default: Vec<bool> = lanes
        .iter()
        .map(|w| match base {
            Some((name, oid)) => w.branch.as_deref() == Some(name.as_str()) || w.head == *oid,
            None => w.is_main,
        })
        .collect();
    let is_active: Vec<bool> = lanes
        .iter()
        .map(|w| {
            w.dirty_files.is_some_and(|n| n > 0)
                || active_paths.is_some_and(|set| set.contains(&w.path))
        })
        .collect();

    let lane_paths: Vec<Option<&HashSet<String>>> = lanes
        .iter()
        .map(|w| changed_by_head.get(&w.head).map(|d| &d.paths))
        .collect();

    pairs.sort_by_key(|&(i, j)| {
        let involves_default = is_default[i] || is_default[j];
        let active_count = u8::from(is_active[i]) + u8::from(is_active[j]);
        let overlap = match (lane_paths[i], lane_paths[j]) {
            (Some(a), Some(b)) => {
                let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
                small.iter().filter(|p| large.contains(*p)).count()
            }
            _ => 0,
        };
        (
            is_remote_lane(lanes[i]) || is_remote_lane(lanes[j]),
            usize::MAX - overlap,
            u8::from(!involves_default),
            2u8.saturating_sub(active_count),
            i,
            j,
        )
    });
}

/// Runs one `git diff-tree --stdin -r -t --raw -z` to map each lane's HEAD OID
/// to the paths it changed relative to `base_oid`. `-t` lists directories too,
/// which is how a directory that is gone at the lane's HEAD is known.
/// Submodules are listed whatever `.gitmodules` says.
///
/// Returns `None` if the command fails, times out, or produces incomplete
/// output so callers fail closed and verify pairs explicitly. When a single
/// lane exceeds [`MAX_DIFF_PATHS_PER_LANE`], its entry is marked `hit_cap = true`.
fn collect_diff_tree_paths(
    repo: &Path,
    lanes: &[&WorktreeInfo],
    base_oid: Option<&str>,
    overall: Instant,
) -> Option<HashMap<String, DiffTreePaths>> {
    let remaining = overall
        .saturating_duration_since(Instant::now())
        .min(DIFF_TREE_HEURISTIC_BUDGET);
    if remaining.is_zero() {
        return None;
    }
    let mut asked = HashSet::new();
    let mut stdin = String::new();
    for lane in lanes {
        if let Some(base) = base_oid {
            if lane.head == base {
                continue;
            }
        }
        if asked.insert(lane.head.clone()) {
            match base_oid {
                Some(base) => {
                    stdin.push_str(&lane.head);
                    stdin.push(' ');
                    stdin.push_str(base);
                    stdin.push('\n');
                }
                None => {
                    stdin.push_str(&lane.head);
                    stdin.push('\n');
                }
            }
        }
    }
    if asked.is_empty() {
        return Some(HashMap::new());
    }
    let args: &[&str] = if base_oid.is_some() {
        &[
            "diff-tree",
            "--stdin",
            "-r",
            "-t",
            "--raw",
            "-z",
            "--ignore-submodules=none",
        ]
    } else {
        &[
            "diff-tree",
            "--stdin",
            "--root",
            "-r",
            "-t",
            "--raw",
            "-z",
            "--ignore-submodules=none",
        ]
    };
    let run = git_captured_with_stdin_timeout(repo, args, stdin.as_bytes(), remaining).ok()?;
    if !run.success || run.incomplete.is_some() {
        return None;
    }
    let mut out: HashMap<String, DiffTreePaths> = HashMap::new();
    let mut current: Option<String> = None;
    let mut tokens = run.stdout.split(|&b| b == 0).filter(|t| !t.is_empty());
    while let Some(token) = tokens.next() {
        let text = String::from_utf8_lossy(token);
        let Some(change) = text.strip_prefix(':') else {
            // Either a commit header, or output this parser does not know.
            if !asked.contains(text.as_ref()) {
                return None;
            }
            current = Some(text.into_owned());
            continue;
        };
        // `:<old mode> <new mode> <old oid> <new oid> <status>`, then the path.
        let mut fields = change.split(' ');
        let (old_mode, new_mode) = (fields.next()?, fields.next()?);
        let status = fields.nth(2)?;
        let path = String::from_utf8_lossy(tokens.next()?).into_owned();
        let entry = out.entry(current.clone()?).or_default();
        if old_mode == TREE_MODE || new_mode == TREE_MODE {
            if status == "D" {
                entry.removed_dirs.insert(path);
            }
            continue;
        }
        if entry.paths.len() >= MAX_DIFF_PATHS_PER_LANE {
            entry.hit_cap = true;
            continue;
        }
        if status == "A" {
            entry.added.insert(path.clone());
        }
        entry.paths.insert(path);
    }
    Some(out)
}

/// Git's mode for a directory entry in raw diff output.
const TREE_MODE: &str = "040000";

/// Cap on sibling worktrees checked during a single-path committed-divergence scan.
const MAX_COMMITTED_PATH_SIBLINGS: usize = 16;

/// One sibling worktree with committed-but-unmerged edits to a path relative to
/// the caller's worktree HEAD.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommittedPathDivergence {
    pub worktree: String,
    pub branch: String,
    pub head: String,
    /// Paths touched in this sibling (for single-path scans, contains `[target]`;
    /// for repo-wide scans, contains the overlapping / conflicting paths).
    pub paths: Vec<String>,
    /// True when quarantined `merge-tree` reported a direct merge conflict on
    /// at least one of `paths`.
    pub merge_conflict: bool,
}

/// Result of a bounded local committed-divergence scan.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CommittedPathScan {
    pub ok: bool,
    pub incomplete_reason: String,
    pub diverged: Vec<CommittedPathDivergence>,
}

/// Checks whether any sibling worktree holds committed-but-unmerged edits to
/// `target` relative to `here`, using local `git rev-list` and a quarantined
/// [`ObjectQuarantine::open_stream`] `merge-tree` check (zero network calls,
/// repository object database untouched).
///
/// Any timeout, partial-clone refusal, or `MergeCandidate::Unknown` is reported
/// in `incomplete_reason` (`ok = false`) and never returned as a silent clean pass.
pub fn committed_divergence_for_path(
    repo_path: &str,
    here: &Path,
    target: &str,
    budget: Duration,
) -> CommittedPathScan {
    committed_divergence_for_path_with_worktrees(repo_path, here, target, budget, None)
}

/// Same as [`committed_divergence_for_path`], reusing an already-fetched
/// `worktree::list_worktrees_lite` listing when available so hot
/// `collision-guard` paths spawn zero extra git subprocesses when no sibling
/// worktree has diverged from `here`'s HEAD commit.
pub(crate) fn committed_divergence_for_path_with_worktrees(
    repo_path: &str,
    here: &Path,
    target: &str,
    budget: Duration,
    prelisted: Option<&[WorktreeInfo]>,
) -> CommittedPathScan {
    let started = Instant::now();
    let deadline = started.checked_add(budget).unwrap_or(started);
    if target.trim().is_empty() {
        return CommittedPathScan {
            ok: true,
            ..CommittedPathScan::default()
        };
    }
    let owned_listing: Vec<WorktreeInfo>;
    let listing: &[WorktreeInfo] = match prelisted {
        Some(list) => list,
        None => match worktree::list_worktrees_lite(repo_path) {
            Ok(list) => {
                owned_listing = list;
                &owned_listing
            }
            Err(error) => {
                return CommittedPathScan {
                    ok: false,
                    incomplete_reason: format!(
                        "committed divergence check could not list worktrees: {}",
                        error.into_message()
                    ),
                    diverged: Vec::new(),
                };
            }
        },
    };
    let valid: Vec<&WorktreeInfo> = listing
        .iter()
        .filter(|wt| !wt.is_bare && crate::engine::git_writer::is_full_oid(&wt.head))
        .collect();
    let Some(here_wt) = valid
        .iter()
        .copied()
        .find(|wt| crate::insights::same_path(&wt.path, here))
    else {
        return CommittedPathScan {
            ok: true,
            ..CommittedPathScan::default()
        };
    };

    let all_siblings: Vec<&WorktreeInfo> = valid
        .into_iter()
        .filter(|wt| !crate::insights::same_path(&wt.path, here) && wt.head != here_wt.head)
        .collect();
    if all_siblings.is_empty() {
        return CommittedPathScan {
            ok: true,
            ..CommittedPathScan::default()
        };
    }

    let repo = match validate_repo_git_safe(repo_path) {
        Ok(repo) => repo,
        Err(error) => {
            return CommittedPathScan {
                ok: false,
                incomplete_reason: format!(
                    "committed divergence check could not validate repository: {}",
                    error.into_message()
                ),
                diverged: Vec::new(),
            };
        }
    };
    if let Err(reason) = refuse_partial_clone(&repo) {
        return CommittedPathScan {
            ok: false,
            incomplete_reason: format!(
                "committed divergence check skipped: {}",
                reason.into_message()
            ),
            diverged: Vec::new(),
        };
    }

    let mut incomplete_reasons: Vec<String> = Vec::new();
    if all_siblings.len() > MAX_COMMITTED_PATH_SIBLINGS {
        incomplete_reasons.push(format!(
            "only the first {MAX_COMMITTED_PATH_SIBLINGS} of {} diverged sibling worktrees were checked",
            all_siblings.len()
        ));
    }
    let siblings = &all_siblings[..all_siblings.len().min(MAX_COMMITTED_PATH_SIBLINGS)];

    let mut touched_siblings: Vec<&WorktreeInfo> = Vec::new();
    let mut unique_heads: Vec<&str> = Vec::new();
    let mut seen_heads: HashSet<&str> = HashSet::new();
    for sibling in siblings {
        if seen_heads.insert(sibling.head.as_str()) {
            unique_heads.push(sibling.head.as_str());
        }
    }

    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        incomplete_reasons.push("committed divergence check reached its time budget".into());
    } else {
        let mut stdin = String::new();
        for &head in &unique_heads {
            stdin.push_str(head);
            stdin.push('\n');
        }
        stdin.push('^');
        stdin.push_str(&here_wt.head);
        stdin.push('\n');

        let args = ["rev-list", "--stdin", "--", target];
        match git_captured_with_stdin_timeout(&repo, &args, stdin.as_bytes(), remaining) {
            Ok(out) if out.success && out.incomplete.is_none() => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let touched_commits: Vec<&str> = stdout
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect();
                if !touched_commits.is_empty() {
                    if unique_heads.len() == 1 {
                        touched_siblings.extend(siblings.iter().copied());
                    } else {
                        match crate::engine::gix_pool::reachable_targets_from_tips(
                            &repo,
                            &unique_heads,
                            &here_wt.head,
                            &touched_commits,
                        ) {
                            Ok(Some(touched_heads)) => {
                                for sibling in siblings {
                                    if touched_heads.contains(sibling.head.as_str()) {
                                        touched_siblings.push(*sibling);
                                    }
                                }
                            }
                            Ok(None) => {
                                // Fallback when gix cannot open the repository (e.g. reftables,
                                // shallow/graft/replace, or commit graph exceeds walk cap).
                                collect_touched_siblings_sequential(
                                    &repo,
                                    &here_wt.head,
                                    siblings,
                                    target,
                                    deadline,
                                    &mut touched_siblings,
                                    &mut incomplete_reasons,
                                );
                            }
                            Err(err) => {
                                incomplete_reasons.push(format!(
                                    "could not compare committed history: {}",
                                    err.into_message()
                                ));
                            }
                        }
                    }
                }
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let detail = stderr.trim();
                let reason = if !detail.is_empty() {
                    detail.to_string()
                } else if let Some(inc) = out.incomplete {
                    format!("{inc:?}")
                } else {
                    "git rev-list failed".to_string()
                };
                incomplete_reasons.push(format!("could not compare committed history: {reason}"));
            }
            Err(err) => {
                incomplete_reasons.push(format!(
                    "could not compare committed history: {}",
                    err.into_message()
                ));
            }
        }
    }

    let mut diverged = Vec::new();
    if !touched_siblings.is_empty() {
        match ObjectQuarantine::open_stream(&repo, deadline) {
            Ok(mut stream) => {
                for sibling in touched_siblings {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    let merge_conflict = if remaining.is_zero() {
                        incomplete_reasons
                            .push("quarantined merge-tree check reached its time budget".into());
                        false
                    } else {
                        let pair_deadline = Instant::now()
                            .checked_add(PAIR_BUDGET)
                            .unwrap_or(deadline)
                            .min(deadline);
                        match stream.merge_candidate_until(
                            &here_wt.head,
                            &sibling.head,
                            pair_deadline,
                        ) {
                            MergeCandidate::Conflict { paths, .. } => {
                                paths.iter().any(|p| p == target)
                            }
                            MergeCandidate::Clean { .. } => false,
                            MergeCandidate::Unknown { reason } => {
                                incomplete_reasons.push(format!(
                                    "quarantined merge-tree for {} was inconclusive: {reason}",
                                    sibling.path
                                ));
                                false
                            }
                        }
                    };
                    diverged.push(CommittedPathDivergence {
                        worktree: sibling.path.clone(),
                        branch: sibling.branch.clone().unwrap_or_default(),
                        head: sibling.head.clone(),
                        paths: vec![target.to_string()],
                        merge_conflict,
                    });
                }
            }
            Err(err) => {
                incomplete_reasons.push(format!("quarantined merge-tree could not start: {err}"));
                for sibling in touched_siblings {
                    diverged.push(CommittedPathDivergence {
                        worktree: sibling.path.clone(),
                        branch: sibling.branch.clone().unwrap_or_default(),
                        head: sibling.head.clone(),
                        paths: vec![target.to_string()],
                        merge_conflict: false,
                    });
                }
            }
        }
    }

    CommittedPathScan {
        ok: incomplete_reasons.is_empty(),
        incomplete_reason: incomplete_reasons.join("; "),
        diverged,
    }
}

/// Repo-wide bounded committed-divergence scan between `here` and all sibling
/// worktrees, used by the standalone CLI / git `pre-push` gate.
///
/// Uses [`ObjectQuarantine::open_stream`] for pairwise `merge-tree` conflict
/// detection AND local `git diff-tree` intersection against each pair's merge-base
/// so committed-but-unmerged sibling overlaps on the same files are caught
/// before pushing.
pub fn committed_divergence_for_repo(
    repo_path: &str,
    here: &Path,
    paths_filter: Option<&HashSet<String>>,
    budget: Duration,
) -> CommittedPathScan {
    let started = Instant::now();
    let deadline = started.checked_add(budget).unwrap_or(started);
    let repo = match validate_repo_git_safe(repo_path) {
        Ok(repo) => repo,
        Err(error) => {
            return CommittedPathScan {
                ok: false,
                incomplete_reason: format!(
                    "committed divergence check could not validate repository: {}",
                    error.into_message()
                ),
                diverged: Vec::new(),
            };
        }
    };
    if let Err(reason) = refuse_partial_clone(&repo) {
        return CommittedPathScan {
            ok: false,
            incomplete_reason: format!(
                "committed divergence check skipped: {}",
                reason.into_message()
            ),
            diverged: Vec::new(),
        };
    }
    let listing = match worktree::list_worktrees_lite(repo_path) {
        Ok(listing) => listing,
        Err(error) => {
            return CommittedPathScan {
                ok: false,
                incomplete_reason: format!(
                    "committed divergence check could not list worktrees: {}",
                    error.into_message()
                ),
                diverged: Vec::new(),
            };
        }
    };
    let valid: Vec<&WorktreeInfo> = listing
        .iter()
        .filter(|wt| !wt.is_bare && crate::engine::git_writer::is_full_oid(&wt.head))
        .collect();
    let Some(here_wt) = valid
        .iter()
        .copied()
        .find(|wt| crate::insights::same_path(&wt.path, here))
    else {
        return CommittedPathScan {
            ok: true,
            ..CommittedPathScan::default()
        };
    };

    let all_siblings: Vec<&WorktreeInfo> = valid
        .into_iter()
        .filter(|wt| !crate::insights::same_path(&wt.path, here) && wt.head != here_wt.head)
        .collect();
    if all_siblings.is_empty() {
        return CommittedPathScan {
            ok: true,
            ..CommittedPathScan::default()
        };
    }

    let mut incomplete_reasons: Vec<String> = Vec::new();
    if all_siblings.len() > MAX_MERGE_PAIRS {
        incomplete_reasons.push(format!(
            "only the first {MAX_MERGE_PAIRS} of {} diverged sibling worktrees were checked",
            all_siblings.len()
        ));
    }
    let siblings = &all_siblings[..all_siblings.len().min(MAX_MERGE_PAIRS)];

    let mut unique_sibling_heads: Vec<&str> = Vec::new();
    let mut seen_sibling_heads: HashSet<&str> = HashSet::new();
    for sibling in siblings {
        if seen_sibling_heads.insert(sibling.head.as_str()) {
            unique_sibling_heads.push(sibling.head.as_str());
        }
    }

    let mut base_by_sibling: HashMap<String, Option<String>> =
        match crate::engine::gix_pool::merge_bases_against(
            &repo,
            &here_wt.head,
            &unique_sibling_heads,
        ) {
            Ok(Some(map)) => map,
            Ok(None) => HashMap::new(),
            Err(err) => {
                incomplete_reasons.push(format!(
                    "could not compute merge-base in process: {}",
                    err.into_message()
                ));
                HashMap::new()
            }
        };

    // Fallback to `git merge-base` only for sibling heads not resolved in process
    // (e.g., reftable repositories, criss-cross merges, or walks exceeding the cap).
    for &sib_head in &unique_sibling_heads {
        if base_by_sibling.contains_key(sib_head) {
            continue;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            incomplete_reasons.push("committed divergence check reached its time budget".into());
            break;
        }
        match git_captured_with_stdin_timeout(
            &repo,
            &["merge-base", &here_wt.head, sib_head],
            b"",
            remaining,
        ) {
            Ok(out) if out.success && out.incomplete.is_none() => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let base = stdout.trim();
                if crate::engine::git_writer::is_full_oid(base) {
                    base_by_sibling.insert(sib_head.to_string(), Some(base.to_string()));
                } else {
                    base_by_sibling.insert(sib_head.to_string(), None);
                }
            }
            Ok(out) if out.incomplete.is_some() => {
                incomplete_reasons.push(format!(
                    "merge-base lookup for {sib_head} was incomplete: {:?}",
                    out.incomplete
                ));
            }
            Ok(_) => {
                base_by_sibling.insert(sib_head.to_string(), None);
            }
            Err(err) => {
                incomplete_reasons.push(format!(
                    "merge-base lookup for {sib_head} failed: {}",
                    err.into_message()
                ));
            }
        }
    }

    // Deduplicate `(head, base)` diff pairs across all siblings so repeated
    // `(here_wt.head, base)` comparisons execute once in a single batched pass.
    let mut diff_pairs: Vec<(String, String)> = Vec::new();
    let mut diff_pair_seen: HashSet<(String, String)> = HashSet::new();
    for &sib_head in &unique_sibling_heads {
        if let Some(Some(base)) = base_by_sibling.get(sib_head) {
            if base != &here_wt.head && base != sib_head {
                let here_pair = (here_wt.head.clone(), base.clone());
                if diff_pair_seen.insert(here_pair.clone()) {
                    diff_pairs.push(here_pair);
                }
                let sib_pair = (sib_head.to_string(), base.clone());
                if diff_pair_seen.insert(sib_pair.clone()) {
                    diff_pairs.push(sib_pair);
                }
            }
        }
    }

    let diff_paths_by_pair: Option<HashMap<(String, String), HashSet<String>>> =
        if diff_pairs.is_empty() {
            Some(HashMap::new())
        } else {
            match diff_tree_paths_batch(&repo, &diff_pairs, deadline) {
                Ok(map) => Some(map),
                Err(err) => {
                    incomplete_reasons.push(format!("diff-tree comparison failed: {err}"));
                    None
                }
            }
        };

    let mut stream = match ObjectQuarantine::open_stream(&repo, deadline) {
        Ok(stream) => Some(stream),
        Err(err) => {
            incomplete_reasons.push(format!("quarantined merge-tree could not start: {err}"));
            None
        }
    };

    let mut diverged = Vec::new();
    for sibling in siblings {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            incomplete_reasons.push("committed divergence check reached its time budget".into());
            break;
        }
        let mut overlap_paths: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        let mut merge_conflict = false;

        if let Some(ref mut quarantine) = stream {
            let pair_deadline = Instant::now()
                .checked_add(PAIR_BUDGET)
                .unwrap_or(deadline)
                .min(deadline);
            match quarantine.merge_candidate_until(&here_wt.head, &sibling.head, pair_deadline) {
                MergeCandidate::Conflict { paths, .. } => {
                    merge_conflict = true;
                    for p in paths {
                        if paths_filter.is_none_or(|filter| filter.contains(&p)) {
                            overlap_paths.insert(p);
                        }
                    }
                }
                MergeCandidate::Clean { .. } => {}
                MergeCandidate::Unknown { reason } => {
                    incomplete_reasons.push(format!(
                        "quarantined merge-tree for {} was inconclusive: {reason}",
                        sibling.path
                    ));
                }
            }
        }

        // Also check committed path overlap since merge-base using the batched diff-tree map.
        if let Some(ref diff_map) = diff_paths_by_pair {
            if let Some(Some(base)) = base_by_sibling.get(&sibling.head) {
                if base != &here_wt.head && base != &sibling.head {
                    let here_key = (here_wt.head.clone(), base.clone());
                    let sib_key = (sibling.head.clone(), base.clone());
                    if let (Some(a), Some(b)) = (diff_map.get(&here_key), diff_map.get(&sib_key)) {
                        for path in a.intersection(b) {
                            if paths_filter.is_none_or(|filter| filter.contains(path)) {
                                overlap_paths.insert(path.clone());
                            }
                        }
                    }
                }
            }
        }

        if merge_conflict || !overlap_paths.is_empty() {
            diverged.push(CommittedPathDivergence {
                worktree: sibling.path.clone(),
                branch: sibling.branch.clone().unwrap_or_default(),
                head: sibling.head.clone(),
                paths: overlap_paths.into_iter().collect(),
                merge_conflict,
            });
        }
    }

    CommittedPathScan {
        ok: incomplete_reasons.is_empty(),
        incomplete_reason: incomplete_reasons.join("; "),
        diverged,
    }
}

fn collect_touched_siblings_sequential<'a>(
    repo: &Path,
    here_head: &str,
    siblings: &[&'a WorktreeInfo],
    target: &str,
    deadline: Instant,
    touched_siblings: &mut Vec<&'a WorktreeInfo>,
    incomplete_reasons: &mut Vec<String>,
) {
    for sibling in siblings {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            incomplete_reasons.push("committed divergence check reached its time budget".into());
            break;
        }
        let range = format!("{here_head}..{}", sibling.head);
        let args = ["rev-list", "-n", "1", &range, "--", target];
        match git_captured_with_stdin_timeout(repo, &args, b"", remaining) {
            Ok(out) if out.success && out.incomplete.is_none() => {
                if !String::from_utf8_lossy(&out.stdout).trim().is_empty() {
                    touched_siblings.push(*sibling);
                }
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let detail = stderr.trim();
                incomplete_reasons.push(format!(
                    "could not compare committed history for {}: {}",
                    sibling.path,
                    if detail.is_empty() {
                        "git rev-list failed"
                    } else {
                        detail
                    }
                ));
            }
            Err(err) => {
                incomplete_reasons.push(format!(
                    "could not compare committed history for {}: {}",
                    sibling.path,
                    err.into_message()
                ));
            }
        }
    }
}

/// Runs a single `git diff-tree --stdin -r --name-only -z --always` across all
/// deduplicated `(head, base)` commit pairs.
///
/// With `--always`, Git emits `<head>\0` for every input pair (even when the
/// trees are identical), allowing exact 1-to-1 positional matching of pairs
/// even when the same `head` appears against multiple distinct `base` commits.
fn diff_tree_paths_batch(
    repo: &Path,
    pairs: &[(String, String)],
    deadline: Instant,
) -> Result<HashMap<(String, String), HashSet<String>>, String> {
    if pairs.is_empty() {
        return Ok(HashMap::new());
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err("time budget expired".into());
    }
    let mut stdin = String::new();
    for (head, base) in pairs {
        stdin.push_str(head);
        stdin.push(' ');
        stdin.push_str(base);
        stdin.push('\n');
    }
    let out = git_captured_with_stdin_timeout(
        repo,
        &[
            "diff-tree",
            "--stdin",
            "-r",
            "--name-only",
            "-z",
            "--always",
            "--ignore-submodules=none",
        ],
        stdin.as_bytes(),
        remaining,
    )
    .map_err(|e| e.into_message())?;
    if !out.success {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "git diff-tree failed".into()
        } else {
            stderr
        });
    }
    if let Some(inc) = out.incomplete {
        return Err(format!("git diff-tree output incomplete: {inc:?}"));
    }

    let mut per_pair: Vec<HashSet<String>> = vec![HashSet::new(); pairs.len()];
    let mut next_idx = 0usize;
    let mut current_idx: Option<usize> = None;
    for token in out.stdout.split(|&b| b == 0) {
        if token.is_empty() {
            continue;
        }
        if next_idx < pairs.len() && token == pairs[next_idx].0.as_bytes() {
            current_idx = Some(next_idx);
            next_idx += 1;
            continue;
        }
        if let Some(idx) = current_idx {
            let paths = &mut per_pair[idx];
            if paths.len() < MAX_DIFF_PATHS_PER_LANE {
                paths.insert(String::from_utf8_lossy(token).into_owned());
            }
        }
    }
    if next_idx != pairs.len() {
        return Err(format!(
            "git diff-tree returned {next_idx} headers for {} requested pairs",
            pairs.len()
        ));
    }

    let mut map = HashMap::with_capacity(pairs.len());
    for (pair, paths) in pairs.iter().cloned().zip(per_pair) {
        map.insert(pair, paths);
    }
    Ok(map)
}

#[cfg(test)]
fn diff_tree_paths_between(
    repo: &Path,
    base: &str,
    head: &str,
    deadline: Instant,
) -> Result<HashSet<String>, String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err("time budget expired".into());
    }
    if base == head {
        return Ok(HashSet::new());
    }
    let out = git_captured_with_stdin_timeout(
        repo,
        &[
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "-r",
            base,
            head,
        ],
        b"",
        remaining,
    )
    .map_err(|e| e.into_message())?;
    if !out.success {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let mut paths = HashSet::new();
    let stdout = String::from_utf8_lossy(&out.stdout);
    for line in stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && paths.len() < MAX_DIFF_PATHS_PER_LANE {
            paths.insert(trimmed.to_string());
        }
    }
    Ok(paths)
}

#[cfg(test)]
#[path = "merge_conflicts_tests.rs"]
mod tests;

#[cfg(test)]
mod stream_tests {
    use super::*;
    use crate::test_support::{git_in, git_repo, write};
    use std::path::PathBuf;

    #[test]
    fn fifty_worktrees_complete_under_5s_prioritize_default_base_and_truncate() {
        let main = git_repo();
        let root = main.path().canonicalize().unwrap();
        write(&root, "seed.txt", "base\n");
        git_in(&root, &["add", "seed.txt"]);
        git_in(&root, &["commit", "-q", "-m", "seed"]);
        let base_oid = crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Synthetic 50-worktree fixture (1 main on default_base + 49 distinct feature lanes)
        // exercising `merge_conflicts_from_lanes` without spending 49x `git worktree add`
        // setup seconds in the test harness.
        let main_info = WorktreeInfo {
            path: root.to_string_lossy().into_owned(),
            name: "main".into(),
            head: base_oid.clone(),
            branch: Some("main".into()),
            is_bare: false,
            is_detached: false,
            is_main: true,
            is_locked: false,
            lock_reason: None,
            is_prunable: false,
            prunable_reason: None,
            dirty_files: Some(0),
            diff_stat: None,
            main_divergence: None,
            active_routes: Vec::new(),
            scan_note: None,
            status_read: worktree::StatusRead::NotRead,
        };
        let mut storage = vec![main_info];
        let base_tree = crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD^{tree}"])
            .unwrap()
            .trim()
            .to_string();
        for i in 0..49 {
            let branch = format!("lane-{i:02}");
            let msg = format!("commit {branch}");
            let tip = crate::engine::git_cli::git_text(
                &root,
                &["commit-tree", &base_tree, "-p", &base_oid, "-m", &msg],
            )
            .unwrap()
            .trim()
            .to_string();
            git_in(
                &root,
                &["update-ref", &format!("refs/heads/{branch}"), &tip],
            );
            storage.push(WorktreeInfo {
                path: PathBuf::from(&root)
                    .join(format!(".lanes/lane-{i:02}"))
                    .to_string_lossy()
                    .into_owned(),
                name: branch.clone(),
                head: tip,
                branch: Some(branch),
                is_bare: false,
                is_detached: false,
                is_main: false,
                is_locked: false,
                lock_reason: None,
                is_prunable: false,
                prunable_reason: None,
                dirty_files: Some(usize::from(i < 5)),
                diff_stat: None,
                main_divergence: None,
                active_routes: Vec::new(),
                scan_note: None,
                status_read: worktree::StatusRead::NotRead,
            });
        }
        let refs: Vec<&WorktreeInfo> = storage.iter().collect();
        let started = Instant::now();
        let report = merge_conflicts_from_lanes(&root, &refs, None, MAX_MERGE_PAIRS, TOTAL_BUDGET);
        let took = started.elapsed();

        assert!(
            took < Duration::from_secs(5),
            "50-worktree conflict check took {took:?} (>= 5s)"
        );
        // All 49 lanes are empty commits directly on `base_oid`: provably
        // path-disjoint, so the pre-filter skips all 1,225 pairs cleanly.
        assert!(
            !report.truncated,
            "expected truncated: false, got {report:?}"
        );
        assert!(report.ok, "disjoint pre-filtered call must report ok: true");
        assert_eq!(report.worktrees, 50);
        assert_eq!(report.pairs_total, 50 * 49 / 2);
        assert_eq!(report.pairs_checked, 0);
        assert_eq!(report.disjoint_skipped, 50 * 49 / 2);
    }

    #[test]
    fn diff_tree_intersection_and_active_lanes_prioritize_conflicting_pairs() {
        let main = git_repo();
        let root = main.path().canonicalize().unwrap();
        write(&root, "shared.txt", "base\n");
        write(&root, "other.txt", "base\n");
        git_in(&root, &["add", "."]);
        git_in(&root, &["commit", "-q", "-m", "base"]);
        let base_oid = crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let make_lane = |name: &str, file: &str, content: &str| {
            git_in(&root, &["checkout", "-q", "-b", name, &base_oid]);
            write(&root, file, content);
            git_in(&root, &["add", "."]);
            git_in(&root, &["commit", "-q", "-m", name]);
            let tip = crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD"])
                .unwrap()
                .trim()
                .to_string();
            git_in(&root, &["checkout", "-q", "main"]);
            WorktreeInfo {
                path: PathBuf::from(&root)
                    .join(format!(".lanes/{name}"))
                    .to_string_lossy()
                    .into_owned(),
                name: name.into(),
                head: tip,
                branch: Some(name.into()),
                is_bare: false,
                is_detached: false,
                is_main: false,
                is_locked: false,
                lock_reason: None,
                is_prunable: false,
                prunable_reason: None,
                dirty_files: Some(0),
                diff_stat: None,
                main_divergence: None,
                active_routes: Vec::new(),
                scan_note: None,
                status_read: worktree::StatusRead::NotRead,
            }
        };

        // 3 non-default lanes: lane-a and lane-c both touch `shared.txt` (conflict!),
        // while lane-b touches `other.txt`. The inverted-index pre-filter skips the
        // 2 disjoint pairs and checks `(lane-a, lane-c)` with zero truncation.
        let lane_a = make_lane("lane-a", "shared.txt", "from a\n");
        let lane_b = make_lane("lane-b", "other.txt", "from b\n");
        let lane_c = make_lane("lane-c", "shared.txt", "from c\n");
        let refs = [&lane_a, &lane_b, &lane_c];

        let report = merge_conflicts_from_lanes(&root, &refs, None, 1, TOTAL_BUDGET);
        assert!(!report.truncated, "{report:?}");
        assert!(report.ok, "{report:?}");
        assert_eq!(report.pairs_checked, 1);
        assert_eq!(report.disjoint_skipped, 2);
        assert_eq!(
            report.conflict, 1,
            "expected conflict pair checked: {report:?}"
        );
    }

    /// However much a branch another clone pushed has in common with a checkout,
    /// and however long it is, the checkouts here are answered first and as if it
    /// were not there.
    #[test]
    fn a_pushed_branch_neither_outranks_nor_unfilters_the_checkouts() {
        let main = git_repo();
        let root = main.path().canonicalize().unwrap();
        for file in ["shared.txt", "x.txt", "y.txt", "other.txt"] {
            write(&root, file, "base\n");
        }
        git_in(&root, &["add", "."]);
        git_in(&root, &["commit", "-q", "-m", "base"]);
        let oid = |rev: &str| {
            crate::engine::git_cli::git_text(&root, &["rev-parse", rev])
                .unwrap()
                .trim()
                .to_string()
        };
        let base = oid("HEAD");
        let lane = |name: &str, files: &[&str]| {
            git_in(&root, &["checkout", "-q", "--detach", &base]);
            for file in files {
                write(&root, file, &format!("{name}\n"));
            }
            git_in(&root, &["commit", "-q", "-a", "-m", name]);
            make_synthetic_wt(&root, name, oid("HEAD"), false)
        };
        let a = lane("a", &["shared.txt", "x.txt", "y.txt"]);
        let b = lane("b", &["other.txt"]);
        let c = lane("c", &["shared.txt"]);
        let mut far = lane("far", &["shared.txt", "x.txt", "y.txt"]);
        far.path = "refs/remotes/origin/far".into();

        let refs = [&far, &a, &b, &c];
        let one = merge_conflicts_from_lanes(&root, &refs, None, 1, TOTAL_BUDGET);
        assert_eq!((one.pairs_checked, one.conflict), (1, 1), "{one:?}");
        assert!(one.truncated, "{one:?}");
        let paths = [&one.items[0].a_path, &one.items[0].b_path];
        assert!(!paths.contains(&&far.path), "{one:?}");

        // Past what one walk follows, only the pushed branch loses the filter.
        let mut stream = String::new();
        for n in 1..=MAX_REV_LIST_COMMITS + 1 {
            stream.push_str("commit refs/heads/long\ncommitter a <a@b.test> 1700000000 +0000\n");
            stream.push_str(&format!(
                "data 1\n.\n{}",
                if n == 1 {
                    format!("from {base}\n")
                } else {
                    String::new()
                }
            ));
            stream.push('\n');
        }
        let ran = crate::engine::git_cli::git_captured_with_stdin(
            &root,
            &["fast-import", "--quiet"],
            stream.as_bytes(),
        )
        .unwrap();
        assert!(ran.success, "{}", String::from_utf8_lossy(&ran.stderr));
        far.head = oid("refs/heads/long");
        let refs = [&a, &b, &c, &far];
        let long = merge_conflicts_from_lanes(&root, &refs, None, 10, TOTAL_BUDGET);
        assert!(long.ok, "{long:?}");
        assert_eq!(long.disjoint_skipped, 2, "a and c with b: {long:?}");
        assert_eq!(long.pairs_checked, 4, "{long:?}");
    }

    fn make_synthetic_wt(root: &Path, name: &str, head: String, is_main: bool) -> WorktreeInfo {
        WorktreeInfo {
            path: root
                .join(format!(".lanes/{name}"))
                .to_string_lossy()
                .into_owned(),
            name: name.into(),
            head,
            branch: Some(name.into()),
            is_bare: false,
            is_detached: false,
            is_main,
            is_locked: false,
            lock_reason: None,
            is_prunable: false,
            prunable_reason: None,
            dirty_files: Some(0),
            diff_stat: None,
            main_divergence: None,
            active_routes: Vec::new(),
            scan_note: None,
            status_read: worktree::StatusRead::NotRead,
        }
    }

    fn commit_single_file_on_parent(
        root: &Path,
        parent: &str,
        file: &str,
        content: &str,
        msg: &str,
    ) -> String {
        let blob = git_captured_with_stdin_timeout(
            root,
            &["hash-object", "-w", "--stdin"],
            content.as_bytes(),
            Duration::from_secs(5),
        )
        .unwrap();
        let blob_oid = String::from_utf8_lossy(&blob.stdout).trim().to_string();
        let ls = crate::engine::git_cli::git_text(root, &["ls-tree", parent]).unwrap();
        let mut tree_input = String::new();
        let mut replaced = false;
        for line in ls.lines() {
            if line.ends_with(&format!("\t{file}")) {
                tree_input.push_str(&format!("100644 blob {blob_oid}\t{file}\n"));
                replaced = true;
            } else {
                tree_input.push_str(line);
                tree_input.push('\n');
            }
        }
        if !replaced {
            tree_input.push_str(&format!("100644 blob {blob_oid}\t{file}\n"));
        }
        let tree = git_captured_with_stdin_timeout(
            root,
            &["mktree"],
            tree_input.as_bytes(),
            Duration::from_secs(5),
        )
        .unwrap();
        let tree_oid = String::from_utf8_lossy(&tree.stdout).trim().to_string();
        crate::engine::git_cli::git_text(root, &["commit-tree", &tree_oid, "-p", parent, "-m", msg])
            .unwrap()
            .trim()
            .to_string()
    }

    #[test]
    fn fifty_and_hundred_branches_prefilter_disjoint_and_check_all_overlapping_pairs() {
        let main = git_repo();
        let root = main.path().canonicalize().unwrap();
        write(&root, "hot_a.txt", "base\n");
        write(&root, "hot_b.txt", "base\n");
        git_in(&root, &["add", "."]);
        git_in(&root, &["commit", "-q", "-m", "base"]);
        let base_oid = crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        for total_branches in [50usize, 100usize] {
            let mut storage = vec![make_synthetic_wt(&root, "main", base_oid.clone(), true)];
            // 4 lanes modify hot_a.txt (C(4,2) = 6 pairs) and 4 lanes modify hot_b.txt
            // (C(4,2) = 6 pairs) -> 12 overlapping conflicting pairs; all other lanes
            // modify distinct files.
            for i in 0..(total_branches - 1) {
                let (file, content) = if i < 4 {
                    ("hot_a.txt".to_string(), format!("hot_a lane {i}\n"))
                } else if i < 8 {
                    ("hot_b.txt".to_string(), format!("hot_b lane {i}\n"))
                } else {
                    (format!("unique_{i:03}.txt"), format!("unique {i}\n"))
                };
                let tip = commit_single_file_on_parent(
                    &root,
                    &base_oid,
                    &file,
                    &content,
                    &format!("l{i}"),
                );
                storage.push(make_synthetic_wt(
                    &root,
                    &format!("lane-{i:03}"),
                    tip,
                    false,
                ));
            }
            let refs: Vec<&WorktreeInfo> = storage.iter().collect();
            let report =
                merge_conflicts_from_lanes(&root, &refs, None, MAX_MERGE_PAIRS, TOTAL_BUDGET);

            let expected_total = (total_branches * (total_branches - 1) / 2) as u32;
            assert!(report.ok, "{total_branches} branches failed: {report:?}");
            assert!(
                !report.truncated,
                "{total_branches} branches must not truncate: {report:?}"
            );
            assert_eq!(report.worktrees, total_branches as u32);
            assert_eq!(report.pairs_total, expected_total);
            assert_eq!(report.pairs_checked, 12);
            assert_eq!(report.conflict, 12);
            assert_eq!(report.disjoint_skipped, expected_total - 12);
        }
    }

    #[test]
    fn stacked_branches_without_shared_base_oid_fall_back_to_odb_verification() {
        let main = git_repo();
        let root = main.path().canonicalize().unwrap();
        write(&root, "foo.txt", "base\n");
        git_in(&root, &["add", "."]);
        git_in(&root, &["commit", "-q", "-m", "base"]);
        let base_oid = crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Stacked scenario:
        //   base -> a1 (edits foo.txt to "intermediate")
        //            ├── a2 (reverts foo.txt back to "base" -> diff-tree base..a2 is EMPTY!)
        //            └── b1 (edits foo.txt to "from b1")
        // Merge-base(a2, b1) is a1, NOT base! Merging a2 and b1 conflicts on foo.txt.
        // The pre-filter MUST detect that a2 and b1 share a1 and fall back to ODB.
        let a1 = commit_single_file_on_parent(&root, &base_oid, "foo.txt", "intermediate\n", "a1");
        let a2 = commit_single_file_on_parent(&root, &a1, "foo.txt", "base\n", "a2 revert");
        let b1 = commit_single_file_on_parent(&root, &a1, "foo.txt", "from b1\n", "b1");

        let wt_a2 = make_synthetic_wt(&root, "stacked-a2", a2, false);
        let wt_b1 = make_synthetic_wt(&root, "stacked-b1", b1, false);
        let refs = [&wt_a2, &wt_b1];

        let report = merge_conflicts_from_lanes(&root, &refs, None, MAX_MERGE_PAIRS, TOTAL_BUDGET);
        assert!(report.ok, "{report:?}");
        assert!(!report.truncated, "{report:?}");
        assert_eq!(
            report.disjoint_skipped, 0,
            "stacked pair must never be skipped as disjoint: {report:?}"
        );
        assert_eq!(report.pairs_checked, 1, "{report:?}");
        assert_eq!(
            report.conflict, 1,
            "ODB merge-tree must catch conflict on stacked revert: {report:?}"
        );
    }

    #[test]
    fn lane_exceeding_max_diff_paths_falls_back_to_odb_verification() {
        let main = git_repo();
        let root = main.path().canonicalize().unwrap();
        write(&root, "seed.txt", "base\n");
        git_in(&root, &["add", "."]);
        git_in(&root, &["commit", "-q", "-m", "base"]);
        let base_oid = crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Build a commit modifying MAX_DIFF_PATHS_PER_LANE + 5 files (including
        // `zzz_conflict.txt` which sorts after the first 2048 paths) using mktree.
        let blob = git_captured_with_stdin_timeout(
            &root,
            &["hash-object", "-w", "--stdin"],
            b"bulk lane content\n",
            Duration::from_secs(5),
        )
        .unwrap();
        let blob_oid = String::from_utf8_lossy(&blob.stdout).trim().to_string();
        let mut tree_input = String::new();
        for i in 0..(MAX_DIFF_PATHS_PER_LANE + 4) {
            tree_input.push_str(&format!("100644 blob {blob_oid}\tf_{i:05}.txt\n"));
        }
        tree_input.push_str(&format!("100644 blob {blob_oid}\tzzz_conflict.txt\n"));
        let tree = git_captured_with_stdin_timeout(
            &root,
            &["mktree"],
            tree_input.as_bytes(),
            Duration::from_secs(5),
        )
        .unwrap();
        let tree_oid = String::from_utf8_lossy(&tree.stdout).trim().to_string();
        let bulk_head = crate::engine::git_cli::git_text(
            &root,
            &["commit-tree", &tree_oid, "-p", &base_oid, "-m", "bulk"],
        )
        .unwrap()
        .trim()
        .to_string();

        let other_head = commit_single_file_on_parent(
            &root,
            &base_oid,
            "zzz_conflict.txt",
            "other lane content\n",
            "other",
        );

        let wt_bulk = make_synthetic_wt(&root, "bulk", bulk_head, false);
        let wt_other = make_synthetic_wt(&root, "other", other_head, false);
        let refs = [&wt_bulk, &wt_other];

        let report = merge_conflicts_from_lanes(&root, &refs, None, MAX_MERGE_PAIRS, TOTAL_BUDGET);
        assert!(report.ok, "{report:?}");
        assert!(!report.truncated, "{report:?}");
        assert_eq!(
            report.disjoint_skipped, 0,
            "capped lane must fall back to ODB verification: {report:?}"
        );
        assert_eq!(report.pairs_checked, 1, "{report:?}");
        assert_eq!(
            report.conflict, 1,
            "ODB must catch conflict on path past MAX_DIFF_PATHS_PER_LANE: {report:?}"
        );
    }

    #[test]
    fn file_directory_conflict_candidate_is_not_skipped_by_prefilter() {
        let main = git_repo();
        let root = main.path().canonicalize().unwrap();
        write(&root, "seed.txt", "base\n");
        git_in(&root, &["add", "."]);
        git_in(&root, &["commit", "-q", "-m", "base"]);
        let base_oid = crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Lane A creates file `pkg`, Lane B creates file `pkg/mod.rs` -> D/F conflict.
        git_in(&root, &["checkout", "-q", "-b", "df-file", &base_oid]);
        write(&root, "pkg", "file at pkg\n");
        git_in(&root, &["add", "."]);
        git_in(&root, &["commit", "-q", "-m", "df-file"]);
        let head_file = crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        git_in(&root, &["checkout", "-q", "-b", "df-dir", &base_oid]);
        write(&root, "pkg/mod.rs", "file inside pkg dir\n");
        git_in(&root, &["add", "."]);
        git_in(&root, &["commit", "-q", "-m", "df-dir"]);
        let head_dir = crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        git_in(&root, &["checkout", "-q", "main"]);

        let wt_a = make_synthetic_wt(&root, "df-file", head_file, false);
        let wt_b = make_synthetic_wt(&root, "df-dir", head_dir, false);
        let refs = [&wt_a, &wt_b];

        let report = merge_conflicts_from_lanes(&root, &refs, None, MAX_MERGE_PAIRS, TOTAL_BUDGET);
        assert!(report.ok, "{report:?}");
        assert_eq!(report.disjoint_skipped, 0, "{report:?}");
        assert_eq!(report.pairs_checked, 1, "{report:?}");
        assert_eq!(
            report.conflict, 1,
            "D/F conflict must be emitted by inverted index and caught by ODB: {report:?}"
        );
    }

    /// One lane renames a directory, another adds a file inside it. The lanes
    /// share no changed path, and git still conflicts (`file location`), so the
    /// prefilter must not count the pair as disjoint. A lane that only deletes
    /// a directory, or adds beside it, stays filtered.
    #[test]
    fn a_directory_rename_against_a_file_added_inside_it_is_not_skipped() {
        let main = git_repo();
        let root = main.path().canonicalize().unwrap();
        for n in 0..3 {
            write(
                &root,
                &format!("a/sub/f{n}"),
                &format!("file {n} of the directory\n"),
            );
            write(&root, &format!("b/f{n}"), &format!("kept {n}\n"));
        }
        git_in(&root, &["add", "."]);
        git_in(&root, &["commit", "-q", "-m", "base"]);
        let head = || {
            crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD"])
                .unwrap()
                .trim()
                .to_string()
        };
        let base_oid = head();
        let lane = |name: &str, change: &dyn Fn()| {
            git_in(&root, &["checkout", "-q", "-b", name, &base_oid]);
            change();
            git_in(&root, &["add", "-A"]);
            git_in(&root, &["commit", "-q", "-m", name]);
            make_synthetic_wt(&root, name, head(), false)
        };
        let renames = lane("renames", &|| git_in(&root, &["mv", "a", "moved"]));
        let adds_inside = lane("adds-inside", &|| write(&root, "a/sub/new", "new\n"));
        let adds_beside = lane("adds-beside", &|| write(&root, "b/new", "new\n"));
        git_in(&root, &["checkout", "-q", "main"]);

        let refs = [&renames, &adds_inside, &adds_beside];
        let report = merge_conflicts_from_lanes(&root, &refs, None, MAX_MERGE_PAIRS, TOTAL_BUDGET);
        assert!(report.ok, "{report:?}");
        assert_eq!(report.conflict, 1, "{report:?}");
        assert_eq!(report.disjoint_skipped, 2, "{report:?}");
        assert_eq!(report.items[0].a_path, renames.path);
        assert_eq!(report.items[0].b_path, adds_inside.path);
    }

    /// Two lanes move one submodule to different commits: that is a shared path,
    /// whatever `.gitmodules` says.
    #[test]
    fn a_submodule_that_diffs_ignore_is_not_skipped() {
        let main = git_repo();
        let root = main.path().canonicalize().unwrap();
        let text = |args: &[&str]| {
            crate::engine::git_cli::git_text(&root, args)
                .unwrap()
                .trim()
                .to_string()
        };
        let submodule_at = |digit: &str| {
            let entry = format!("160000,{},sub", digit.repeat(40));
            git_in(&root, &["update-index", "--add", "--cacheinfo", &entry]);
        };
        write(
            &root,
            ".gitmodules",
            "[submodule \"sub\"]\n\tpath = sub\n\turl = ./sub\n\tignore = all\n",
        );
        git_in(&root, &["add", ".gitmodules"]);
        submodule_at("1");
        git_in(&root, &["commit", "-q", "-m", "base"]);
        let base_oid = text(&["rev-parse", "HEAD"]);
        let lane = |name: &str, digit: &str| {
            submodule_at(digit);
            let tree = text(&["write-tree"]);
            let head = text(&["commit-tree", &tree, "-p", &base_oid, "-m", name]);
            make_synthetic_wt(&root, name, head, false)
        };
        let two = lane("two", "2");
        let three = lane("three", "3");
        submodule_at("1");

        let refs = [&two, &three];
        let report = merge_conflicts_from_lanes(&root, &refs, None, MAX_MERGE_PAIRS, TOTAL_BUDGET);
        assert_eq!(report.disjoint_skipped, 0, "{report:?}");
        assert_eq!(report.conflict, 1, "{report:?}");
        assert_eq!(
            report.items[0].verdict,
            MergeCandidate::Conflict {
                paths: vec!["sub".into()],
                paths_total: 1,
            }
        );
    }

    #[test]
    fn prioritize_pairs_ranks_overlapping_feature_pair_ahead_of_disjoint_default_pair() {
        let main = git_repo();
        let root = main.path().canonicalize().unwrap();
        write(&root, "shared.txt", "base\n");
        write(&root, "other.txt", "base\n");
        git_in(&root, &["add", "."]);
        git_in(&root, &["commit", "-q", "-m", "base"]);
        let base_oid = crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let make_lane = |name: &str, file: &str, content: &str| {
            git_in(&root, &["checkout", "-q", "-b", name, &base_oid]);
            write(&root, file, content);
            git_in(&root, &["add", "."]);
            git_in(&root, &["commit", "-q", "-m", name]);
            let tip = crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD"])
                .unwrap()
                .trim()
                .to_string();
            git_in(&root, &["checkout", "-q", "main"]);
            WorktreeInfo {
                path: PathBuf::from(&root)
                    .join(format!(".lanes/{name}"))
                    .to_string_lossy()
                    .into_owned(),
                name: name.into(),
                head: tip,
                branch: Some(name.into()),
                is_bare: false,
                is_detached: false,
                is_main: false,
                is_locked: false,
                lock_reason: None,
                is_prunable: false,
                prunable_reason: None,
                dirty_files: Some(0),
                diff_stat: None,
                main_divergence: None,
                active_routes: Vec::new(),
                scan_note: None,
                status_read: worktree::StatusRead::NotRead,
            }
        };

        let main_info = WorktreeInfo {
            path: root.to_string_lossy().into_owned(),
            name: "main".into(),
            head: base_oid.clone(),
            branch: Some("main".into()),
            is_bare: false,
            is_detached: false,
            is_main: true,
            is_locked: false,
            lock_reason: None,
            is_prunable: false,
            prunable_reason: None,
            dirty_files: Some(0),
            diff_stat: None,
            main_divergence: None,
            active_routes: Vec::new(),
            scan_note: None,
            status_read: worktree::StatusRead::NotRead,
        };
        let lane_a = make_lane("lane-a", "shared.txt", "from a\n");
        let lane_b = make_lane("lane-b", "shared.txt", "from b\n");
        let lane_c = make_lane("lane-c", "other.txt", "from c\n");
        // Include `main` (default branch) alongside overlapping feature lanes `lane-a` & `lane-b`.
        // Under the old sort key, non-overlapping `(main, lane-a)` displaced `(lane-a, lane-b)` at max_pairs=1.
        let refs = [&main_info, &lane_a, &lane_b, &lane_c];
        let report = merge_conflicts_from_lanes(&root, &refs, None, 1, TOTAL_BUDGET);
        assert!(!report.truncated, "{report:?}");
        assert!(report.ok, "{report:?}");
        assert_eq!(report.pairs_checked, 1);
        assert_eq!(report.disjoint_skipped, 5);
        assert_eq!(
            report.conflict, 1,
            "overlapping feature pair must beat disjoint default-branch pair: {report:?}"
        );
        assert_eq!(report.items[0].a_path, lane_a.path);
        assert_eq!(report.items[0].b_path, lane_b.path);
    }

    #[test]
    fn hundred_worktrees_are_all_considered_and_truncated_at_pair_cap() {
        let main = git_repo();
        let root = main.path().canonicalize().unwrap();
        write(&root, "seed.txt", "base\n");
        git_in(&root, &["add", "seed.txt"]);
        git_in(&root, &["commit", "-q", "-m", "seed"]);
        let base_oid = crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let base_tree = crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD^{tree}"])
            .unwrap()
            .trim()
            .to_string();

        let mut storage = vec![WorktreeInfo {
            path: root.to_string_lossy().into_owned(),
            name: "main".into(),
            head: base_oid.clone(),
            branch: Some("main".into()),
            is_bare: false,
            is_detached: false,
            is_main: true,
            is_locked: false,
            lock_reason: None,
            is_prunable: false,
            prunable_reason: None,
            dirty_files: Some(0),
            diff_stat: None,
            main_divergence: None,
            active_routes: Vec::new(),
            scan_note: None,
            status_read: worktree::StatusRead::NotRead,
        }];
        for i in 0..99 {
            let branch = format!("lane-{i:03}");
            let tip = crate::engine::git_cli::git_text(
                &root,
                &[
                    "commit-tree",
                    &base_tree,
                    "-p",
                    &base_oid,
                    "-m",
                    &format!("commit {branch}"),
                ],
            )
            .unwrap()
            .trim()
            .to_string();
            git_in(
                &root,
                &["update-ref", &format!("refs/heads/{branch}"), &tip],
            );
            storage.push(WorktreeInfo {
                path: PathBuf::from(&root)
                    .join(format!(".lanes/{branch}"))
                    .to_string_lossy()
                    .into_owned(),
                name: branch.clone(),
                head: tip,
                branch: Some(branch),
                is_bare: false,
                is_detached: false,
                is_main: false,
                is_locked: false,
                lock_reason: None,
                is_prunable: false,
                prunable_reason: None,
                dirty_files: Some(0),
                diff_stat: None,
                main_divergence: None,
                active_routes: Vec::new(),
                scan_note: None,
                status_read: worktree::StatusRead::NotRead,
            });
        }
        let refs: Vec<&WorktreeInfo> = storage.iter().collect();
        let report = merge_conflicts_from_lanes(&root, &refs, None, MAX_MERGE_PAIRS, TOTAL_BUDGET);
        assert_eq!(report.worktrees, 100);
        assert_eq!(report.pairs_total, 100 * 99 / 2);
        assert_eq!(report.disjoint_skipped, 100 * 99 / 2);
        assert_eq!(report.pairs_checked, 0);
        assert!(!report.truncated, "{report:?}");
        assert!(report.ok, "{report:?}");
    }

    #[test]
    fn merge_conflicts_within_discovers_pr_refs_and_memoizes_unchanged_pairs() {
        // Its own process: the counter below also counts the merges of every
        // other test that runs meanwhile.
        const CHILD: &str = "GITPULSE_MERGE_MEMO_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let (mut command, _harness) = crate::test_support::isolated_libtest_command(
                "insights::merge_conflicts::stream_tests::merge_conflicts_within_discovers_pr_refs_and_memoizes_unchanged_pairs",
            );
            command.env(CHILD, "1");
            let run = crate::engine::process::run_bounded_capped(
                command,
                "merge memo fixture",
                Duration::from_secs(180),
                None,
                256 * 1024,
            )
            .expect("run fixture");
            let out = String::from_utf8_lossy(&run.stdout);
            assert!(
                run.success && out.contains("1 passed"),
                "{out}\n{}",
                String::from_utf8_lossy(&run.stderr)
            );
            return;
        }
        let main = git_repo();
        let root = main.path().canonicalize().unwrap();
        write(&root, "seed.txt", "base\n");
        git_in(&root, &["add", "seed.txt"]);
        git_in(&root, &["commit", "-q", "-m", "seed"]);
        let base_oid = crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Advance main on seed.txt so it conflicts with PR 42.
        write(&root, "seed.txt", "main edit\n");
        git_in(&root, &["add", "seed.txt"]);
        git_in(&root, &["commit", "-q", "-m", "main edit"]);

        // Create a fetched PR ref under `refs/waylode/pr/42/head` editing seed.txt from base.
        git_in(&root, &["checkout", "-q", "--detach", &base_oid]);
        write(&root, "seed.txt", "pr 42 edit\n");
        git_in(&root, &["add", "seed.txt"]);
        git_in(&root, &["commit", "-q", "-m", "pr 42"]);
        let pr42_oid = crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        git_in(&root, &["update-ref", "refs/waylode/pr/42/head", &pr42_oid]);

        // Also create a legacy `refs/remotes/pr/43` ref with a disjoint edit.
        git_in(&root, &["checkout", "-q", "--detach", &base_oid]);
        write(&root, "pr43.txt", "pr 43 disjoint\n");
        git_in(&root, &["add", "pr43.txt"]);
        git_in(&root, &["commit", "-q", "-m", "pr 43"]);
        let pr43_oid = crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        git_in(&root, &["update-ref", "refs/remotes/pr/43", &pr43_oid]);
        git_in(&root, &["checkout", "-q", "main"]);

        let before_runs = MERGE_TREE_EXECUTIONS.load(std::sync::atomic::Ordering::Relaxed);
        let first = merge_conflicts_within(root.to_str().unwrap(), MAX_MERGE_PAIRS, TOTAL_BUDGET);
        let after_first = MERGE_TREE_EXECUTIONS.load(std::sync::atomic::Ordering::Relaxed);

        assert!(first.ok, "{first:?}");
        assert_eq!(
            first.worktrees, 3,
            "expected main + 2 PR ref lanes, got {first:?}"
        );
        assert_eq!(first.conflict, 1, "{first:?}");
        // Lanes are named as Git lists them, without the `\\?\` `canonicalize` adds.
        let main = crate::engine::process::canonicalize_plain(&root).unwrap();
        let main = main.to_str().unwrap();
        let pr42_conflict = first
            .items
            .iter()
            .find(|item| {
                // PR 42 is also paired with PR 43, which merges cleanly.
                let pr42 = "refs/waylode/pr/42/head";
                (item.a_path == main && item.b_path == pr42)
                    || (item.a_path == pr42 && item.b_path == main)
            })
            .expect("main paired with refs/waylode/pr/42/head");
        assert_eq!(
            pr42_conflict.verdict,
            MergeCandidate::Conflict {
                paths: vec!["seed.txt".to_string()],
                paths_total: 1,
            }
        );
        assert!(
            after_first > before_runs,
            "cold call should execute git merge-tree"
        );

        // Second call with unchanged OIDs must reuse memoized verdicts and skip merge-tree.
        let second = merge_conflicts_within(root.to_str().unwrap(), MAX_MERGE_PAIRS, TOTAL_BUDGET);
        let after_second = MERGE_TREE_EXECUTIONS.load(std::sync::atomic::Ordering::Relaxed);

        assert_eq!(first, second);
        assert_eq!(
            after_second, after_first,
            "warm call with unchanged OIDs must skip re-running git merge-tree"
        );
    }

    #[test]
    fn merge_verdict_cache_never_stores_unknown() {
        let unknown_key = (
            "1111111111111111111111111111111111111111".to_string(),
            "2222222222222222222222222222222222222222".to_string(),
        );
        store_cached_verdict(
            unknown_key.clone(),
            &MergeCandidate::Unknown {
                reason: "transient spawn limit".to_string(),
            },
        );
        assert!(
            cached_verdict(&unknown_key).is_none(),
            "MergeCandidate::Unknown must never be cached"
        );
    }

    fn sequential_path_divergence_reference(
        repo: &Path,
        here_wt: &WorktreeInfo,
        siblings: &[&WorktreeInfo],
        target: &str,
        budget: Duration,
    ) -> CommittedPathScan {
        let deadline = Instant::now() + budget;
        let mut touched_siblings: Vec<&WorktreeInfo> = Vec::new();
        let mut incomplete_reasons: Vec<String> = Vec::new();
        collect_touched_siblings_sequential(
            repo,
            &here_wt.head,
            siblings,
            target,
            deadline,
            &mut touched_siblings,
            &mut incomplete_reasons,
        );
        let mut diverged = Vec::new();
        if !touched_siblings.is_empty() {
            let mut stream = ObjectQuarantine::open_stream(repo, deadline).expect("stream");
            for sibling in touched_siblings {
                let merge_conflict =
                    match stream.merge_candidate_until(&here_wt.head, &sibling.head, deadline) {
                        MergeCandidate::Conflict { paths, .. } => paths.iter().any(|p| p == target),
                        MergeCandidate::Clean { .. } => false,
                        MergeCandidate::Unknown { reason } => {
                            incomplete_reasons.push(reason);
                            false
                        }
                    };
                diverged.push(CommittedPathDivergence {
                    worktree: sibling.path.clone(),
                    branch: sibling.branch.clone().unwrap_or_default(),
                    head: sibling.head.clone(),
                    paths: vec![target.to_string()],
                    merge_conflict,
                });
            }
        }
        CommittedPathScan {
            ok: incomplete_reasons.is_empty(),
            incomplete_reason: incomplete_reasons.join("; "),
            diverged,
        }
    }

    fn sequential_repo_divergence_reference(
        repo: &Path,
        here_wt: &WorktreeInfo,
        siblings: &[&WorktreeInfo],
        paths_filter: Option<&HashSet<String>>,
        budget: Duration,
    ) -> CommittedPathScan {
        let deadline = Instant::now() + budget;
        let mut incomplete_reasons: Vec<String> = Vec::new();
        let mut stream = ObjectQuarantine::open_stream(repo, deadline).expect("stream");
        let mut diverged = Vec::new();
        for sibling in siblings {
            let mut overlap_paths = std::collections::BTreeSet::new();
            let mut merge_conflict = false;
            match stream.merge_candidate_until(&here_wt.head, &sibling.head, deadline) {
                MergeCandidate::Conflict { paths, .. } => {
                    merge_conflict = true;
                    for p in paths {
                        if paths_filter.is_none_or(|filter| filter.contains(&p)) {
                            overlap_paths.insert(p);
                        }
                    }
                }
                MergeCandidate::Clean { .. } => {}
                MergeCandidate::Unknown { reason } => incomplete_reasons.push(reason),
            }
            let base_out = git_captured_with_stdin_timeout(
                repo,
                &["merge-base", &here_wt.head, &sibling.head],
                b"",
                budget,
            )
            .expect("merge-base");
            if base_out.success {
                let base = String::from_utf8_lossy(&base_out.stdout).trim().to_string();
                if crate::engine::git_writer::is_full_oid(&base) {
                    let a = diff_tree_paths_between(repo, &base, &here_wt.head, deadline)
                        .expect("here diff");
                    let b = diff_tree_paths_between(repo, &base, &sibling.head, deadline)
                        .expect("sib diff");
                    for path in a.intersection(&b) {
                        if paths_filter.is_none_or(|filter| filter.contains(path)) {
                            overlap_paths.insert(path.clone());
                        }
                    }
                }
            }
            if merge_conflict || !overlap_paths.is_empty() {
                diverged.push(CommittedPathDivergence {
                    worktree: sibling.path.clone(),
                    branch: sibling.branch.clone().unwrap_or_default(),
                    head: sibling.head.clone(),
                    paths: overlap_paths.into_iter().collect(),
                    merge_conflict,
                });
            }
        }
        CommittedPathScan {
            ok: incomplete_reasons.is_empty(),
            incomplete_reason: incomplete_reasons.join("; "),
            diverged,
        }
    }

    #[test]
    fn batched_committed_divergence_matches_sequential_with_o1_spawns() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let main = root.join("main");
        std::fs::create_dir(&main).unwrap();
        git_in(&main, &["init", "-q", "-b", "main"]);
        write(&main, "shared.txt", "line1\nline2\nline3\nline4\nline5\n");
        write(&main, "early.txt", "v0\n");
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-q", "-m", "base0"]);
        let base0 = crate::engine::git_cli::git_text(&main, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Advance main to base1 so we exercise multiple distinct merge-bases.
        write(&main, "early.txt", "v1\n");
        git_in(&main, &["add", "early.txt"]);
        git_in(&main, &["commit", "-q", "-m", "base1"]);
        let base1 = crate::engine::git_cli::git_text(&main, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Advance main to `here` editing shared.txt line1 and early.txt.
        write(&main, "shared.txt", "MAIN1\nline2\nline3\nline4\nline5\n");
        write(&main, "early.txt", "v2\n");
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-q", "-m", "main edit"]);

        // Create 8 linked worktrees covering disjoint, non-conflicting overlap,
        // conflicting overlap, ancestor, and earlier-base siblings.
        let wt_conflict = root.join("wt-conflict");
        git_in(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "conflict",
                wt_conflict.to_str().unwrap(),
                &base1,
            ],
        );
        write(
            &wt_conflict,
            "shared.txt",
            "CONFLICT1\nline2\nline3\nline4\nline5\n",
        );
        git_in(&wt_conflict, &["add", "."]);
        git_in(&wt_conflict, &["commit", "-q", "-m", "conflict"]);

        let wt_clean_overlap = root.join("wt-overlap");
        git_in(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "overlap",
                wt_clean_overlap.to_str().unwrap(),
                &base1,
            ],
        );
        write(
            &wt_clean_overlap,
            "shared.txt",
            "line1\nline2\nline3\nline4\nSIB5\n",
        );
        git_in(&wt_clean_overlap, &["add", "."]);
        git_in(&wt_clean_overlap, &["commit", "-q", "-m", "overlap"]);

        let wt_ancestor = root.join("wt-ancestor");
        git_in(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "ancestor",
                wt_ancestor.to_str().unwrap(),
                &base0,
            ],
        );

        let wt_early_base = root.join("wt-early");
        git_in(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "early",
                wt_early_base.to_str().unwrap(),
                &base0,
            ],
        );
        write(&wt_early_base, "early.txt", "early-branch\n");
        git_in(&wt_early_base, &["add", "."]);
        git_in(&wt_early_base, &["commit", "-q", "-m", "early edit"]);

        for i in 0..4 {
            let wt = root.join(format!("wt-disjoint-{i}"));
            let branch = format!("disjoint-{i}");
            let base = if i % 2 == 0 { &base1 } else { &base0 };
            git_in(
                &main,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    &branch,
                    wt.to_str().unwrap(),
                    base,
                ],
            );
            write(&wt, &format!("only_{i}.txt"), &format!("content {i}\n"));
            git_in(&wt, &["add", "."]);
            git_in(&wt, &["commit", "-q", "-m", &format!("disjoint {i}")]);
        }

        let main_str = main.to_str().unwrap();
        let listing = worktree::list_worktrees_lite(main_str).expect("listing");
        let here_wt = listing
            .iter()
            .find(|wt| crate::insights::same_path(&wt.path, &main))
            .expect("here_wt");
        let siblings: Vec<&WorktreeInfo> = listing
            .iter()
            .filter(|wt| !crate::insights::same_path(&wt.path, &main) && wt.head != here_wt.head)
            .collect();
        assert_eq!(siblings.len(), 8);

        let budget = Duration::from_secs(10);

        // 1. Single-path scan parity + O(1) spawns on touched path ("shared.txt").
        let expected_path =
            sequential_path_divergence_reference(&main, here_wt, &siblings, "shared.txt", budget);
        let (actual_path, path_labels) = crate::engine::process::spawn_labels_during(|| {
            committed_divergence_for_path_with_worktrees(
                main_str,
                &main,
                "shared.txt",
                budget,
                Some(&listing),
            )
        });
        assert_eq!(actual_path, expected_path, "batched path scan parity");
        let rev_list_spawns = path_labels
            .iter()
            .filter(|label| label.contains("rev-list"))
            .count();
        assert_eq!(
            rev_list_spawns, 1,
            "expected 1 batched rev-list spawn across 8 siblings, got {rev_list_spawns}: {path_labels:?}"
        );

        // 2. Single-path scan on untouched path: 1 rev-list spawn, 0 merge-tree
        // spawns, whatever the number of siblings. The two `git config` reads
        // tell a partial clone, where a walk or a merge would make git fetch;
        // git itself answers them because it decides what a boolean is.
        let (clean_path, clean_labels) = crate::engine::process::spawn_labels_during(|| {
            committed_divergence_for_path_with_worktrees(
                main_str,
                &main,
                "untouched.txt",
                budget,
                Some(&listing),
            )
        });
        assert!(clean_path.ok && clean_path.diverged.is_empty());
        assert_eq!(
            clean_labels,
            ["git config", "git config", "git rev-list"],
            "clean path scan should spawn only the partial-clone check and 1 rev-list"
        );

        // 3. Repo-wide scan parity + O(1) spawns (unfiltered and filtered).
        let expected_repo =
            sequential_repo_divergence_reference(&main, here_wt, &siblings, None, budget);
        let (actual_repo, repo_labels) = crate::engine::process::spawn_labels_during(|| {
            committed_divergence_for_repo(main_str, &main, None, budget)
        });
        assert_eq!(actual_repo, expected_repo, "batched repo scan parity");
        let merge_base_spawns = repo_labels
            .iter()
            .filter(|label| label.contains("merge-base"))
            .count();
        let diff_tree_spawns = repo_labels
            .iter()
            .filter(|label| label.contains("diff-tree"))
            .count();
        assert_eq!(
            merge_base_spawns, 0,
            "expected 0 git merge-base spawns (in-process via gix_pool), got {repo_labels:?}"
        );
        assert_eq!(
            diff_tree_spawns, 1,
            "expected 1 batched git diff-tree --stdin spawn across 8 siblings, got {repo_labels:?}"
        );

        let filter: HashSet<String> = ["early.txt".to_string()].into_iter().collect();
        let expected_filtered =
            sequential_repo_divergence_reference(&main, here_wt, &siblings, Some(&filter), budget);
        let actual_filtered = committed_divergence_for_repo(main_str, &main, Some(&filter), budget);
        assert_eq!(
            actual_filtered, expected_filtered,
            "batched filtered repo scan parity"
        );
    }
}
