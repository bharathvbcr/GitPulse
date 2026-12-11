//! Isolated local shadow bare Git mirror with multi-signal PR patch-ID clustering.
//!
//! Mirroring thousands of pull request refs directly into a user's primary
//! repository bloats `.git/refs`, slows `ref_cache`, and triggers hidden-history
//! caps. Instead, this module provisions a separate bare Git repository under
//! Waylode's cache directory and borrows base objects from the primary
//! repository via `objects/info/alternates` (mirroring the isolation concept in
//! [`crate::engine::object_quarantine`]).
//!
//! Key safety invariants:
//! - Every entry point enforces repository trust via [`validate_repo`] on the
//!   primary repository before provisioning, syncing, or querying a mirror.
//! - Partial clones (`promisor` remotes) are refused via [`refuse_partial_clone`]
//!   so alternates never trigger lazy network fetches.
//! - Zero refs, loose objects, packs, or locks are written inside the primary
//!   repository's `.git` directory.
//! - Primary repository GC or repacking that invalidates alternates is detected
//!   and triggers a clean rebuild of the shadow mirror without touching the
//!   primary repository.
//! - All Git subprocesses execute through [`crate::engine::git_cli`] inside
//!   [`with_background_processes`] so background QoS and spawn budgets apply.
//! - Clustering and deduplication plan generation are 100% offline, local-first,
//!   and dry-run only (`remote_mutations_executed == 0`).

use crate::engine::git_cli::{
    git_captured, git_captured_with_stdin, git_global_with_timeout, git_text, git_with_timeout,
    resolve_git_common_dir, validate_repo,
};
use crate::engine::object_quarantine::{
    refuse_partial_clone, MergeOutcome, ObjectQuarantine, QuarantineError,
};
use crate::engine::process::{with_background_processes, DEFAULT_TIMEOUT, NETWORK_TIMEOUT};
use crate::engine::sqlite_wal::{enter_wal, LEDGER_WAL_PATIENCE};
use crate::github::forge::{classify_remote_url, configured_self_hosted_gitlab_hosts, ForgeKind};
use crate::ipc_error::CommandError;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default upper bound on pull request refs mirrored per repository.
pub const DEFAULT_MAX_PR_REFS: u32 = 2_000;
/// Hard ceiling on pull request refs mirrored in a single sync pass.
pub const HARD_MAX_PR_REFS: u32 = 10_000;
/// Default disk-space budget for a single repository's shadow mirror cache (512 MiB).
pub const DEFAULT_MAX_CACHE_BYTES: u64 = 512 * 1024 * 1024;
/// Number of PR refspecs fetched per `git fetch` invocation to bound argv and timeouts.
const FETCH_BATCH_SIZE: usize = 200;
/// Maximum commits inspected per PR when collecting per-commit `patch-id` sets.
const MAX_COMMITS_PER_PR: usize = 128;
/// Per-batch deadline for quarantined `git merge-tree --write-tree` checks.
const MERGE_TREE_BATCH_BUDGET: Duration = Duration::from_secs(60);
/// SQLite busy handler timeout for the shadow mirror index.
const INDEX_BUSY_TIMEOUT: Duration = Duration::from_millis(250);
/// Schema version for `index.sqlite`.
const INDEX_SCHEMA_VERSION: i64 = 1;
/// Subdirectory under Waylode's cache root holding all shadow mirrors.
const SHADOW_MIRRORS_DIR: &str = "shadow-mirrors";

/// Tier of semantic equivalence detected between two or more pull requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClusterTier {
    /// Pull requests produce the exact same canonical `git patch-id --stable`.
    ExactPatchId,
    /// Pull requests have different diff contexts (e.g. rebased on different base
    /// commits) but produce the exact same clean `git merge-tree --write-tree` hash.
    IdenticalMergedTree,
    /// Pull requests share one or more individual commit `patch-id`s (e.g. rebased
    /// commit stacks or partial cherry-picks).
    SharedCommitSet,
}

/// Configuration for a bounded shadow-mirror sync pass.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShadowMirrorSyncOptions {
    /// Git remote name in the primary repository (defaults to `"origin"`).
    pub remote_name: Option<String>,
    /// Target base branch to diff and `merge-tree` against (defaults to primary HEAD branch or `"main"`).
    pub target_branch: Option<String>,
    /// Maximum number of pull request refs to mirror (defaults to [`DEFAULT_MAX_PR_REFS`]).
    pub max_prs: Option<u32>,
    /// Maximum disk budget in bytes for the shadow mirror cache (defaults to [`DEFAULT_MAX_CACHE_BYTES`]).
    pub max_cache_bytes: Option<u64>,
    /// Explicit forge kind override (`"github"`, `"gitlab"`, `"bitbucket"`); inferred from remote URL if omitted.
    pub forge_kind: Option<ForgeKind>,
}

/// Summary returned after syncing and indexing a repository's shadow bare mirror.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowMirrorSyncReport {
    pub repo_path: String,
    pub mirror_path: String,
    pub forge_kind: String,
    pub remote_name: String,
    pub target_branch: String,
    pub target_oid: String,
    pub fetched_refs: usize,
    pub indexed_prs: usize,
    pub skipped_unchanged_prs: usize,
    pub pruned_refs: usize,
    pub recovered_from_gc: bool,
    pub rebuilt_count: u64,
    pub disk_usage_bytes: u64,
    pub max_cache_bytes: u64,
    pub truncated: bool,
    pub errors: Vec<String>,
}

/// Multi-signal fingerprint stored per mirrored pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowMirrorPrSummary {
    pub pr_number: u64,
    pub ref_name: String,
    pub head_oid: String,
    pub merge_base_oid: String,
    pub canonical_patch_id: Option<String>,
    pub merged_tree_oid: Option<String>,
    pub merge_state: String,
    pub commit_count: usize,
}

/// A single equivalence cluster discovered offline from the shadow mirror index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowMirrorCluster {
    pub cluster_id: String,
    pub tier: ClusterTier,
    pub signal_value: String,
    pub shared_commit_count: usize,
    pub jaccard_similarity_pct: u8,
    pub prs: Vec<ShadowMirrorPrSummary>,
}

/// Offline multi-signal clustering report served from the shadow mirror SQLite WAL index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowMirrorClusterReport {
    pub repo_path: String,
    pub mirror_path: String,
    pub target_branch: String,
    pub target_oid: String,
    pub indexed_pr_count: usize,
    pub cluster_count: usize,
    pub exact_patch_id_clusters: usize,
    pub identical_merged_tree_clusters: usize,
    pub shared_commit_set_clusters: usize,
    pub disk_usage_bytes: u64,
    pub clusters: Vec<ShadowMirrorCluster>,
}

/// One dry-run deduplication recommendation for explicit human review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowMirrorDedupAction {
    pub cluster_id: String,
    pub tier: ClusterTier,
    pub canonical_pr: u64,
    pub candidate_duplicate_prs: Vec<u64>,
    pub suggested_action: String,
    pub confidence: String,
    pub reason: String,
}

/// Exportable dry-run deduplication plan. Never executes remote closures or merges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowMirrorDedupPlan {
    pub repo_path: String,
    pub target_branch: String,
    pub target_oid: String,
    pub dry_run: bool,
    pub requires_human_approval: bool,
    pub remote_mutations_executed: usize,
    pub total_clusters: usize,
    pub total_candidate_duplicates: usize,
    pub actions: Vec<ShadowMirrorDedupAction>,
}

/// Internal row loaded from `pr_signals` in `index.sqlite`.
#[derive(Debug, Clone)]
struct IndexedPrRow {
    pr_number: u64,
    ref_name: String,
    head_oid: String,
    base_oid: String,
    merge_base_oid: String,
    canonical_patch_id: Option<String>,
    merged_tree_oid: Option<String>,
    merge_state: String,
    commit_patch_ids: Vec<String>,
    commit_count: usize,
}

impl IndexedPrRow {
    fn to_summary(&self) -> ShadowMirrorPrSummary {
        ShadowMirrorPrSummary {
            pr_number: self.pr_number,
            ref_name: self.ref_name.clone(),
            head_oid: self.head_oid.clone(),
            merge_base_oid: self.merge_base_oid.clone(),
            canonical_patch_id: self.canonical_patch_id.clone(),
            merged_tree_oid: self.merged_tree_oid.clone(),
            merge_state: self.merge_state.clone(),
            commit_count: self.commit_count,
        }
    }
}

/// Resolved canonical identity and cache layout for a trusted repository's shadow mirror.
#[derive(Debug, Clone)]
struct MirrorLayout {
    primary_repo: PathBuf,
    canonical_common_dir: PathBuf,
    primary_objects_dir: PathBuf,
    mirror_root: PathBuf,
    mirror_git_dir: PathBuf,
    index_db_path: PathBuf,
}

/// Refspec pattern used to discover and fetch pull request heads for a forge.
#[derive(Debug, Clone, Copy)]
struct ForgeRefPattern {
    prefix: &'static str,
    suffix: &'static str,
    ls_remote_pattern: &'static str,
}

fn forge_ref_pattern(kind: ForgeKind) -> ForgeRefPattern {
    match kind {
        ForgeKind::GitHub => ForgeRefPattern {
            prefix: "refs/pull/",
            suffix: "/head",
            ls_remote_pattern: "refs/pull/*/head",
        },
        ForgeKind::GitLab => ForgeRefPattern {
            prefix: "refs/merge-requests/",
            suffix: "/head",
            ls_remote_pattern: "refs/merge-requests/*/head",
        },
        ForgeKind::Bitbucket => ForgeRefPattern {
            prefix: "refs/pull-requests/",
            suffix: "/from",
            ls_remote_pattern: "refs/pull-requests/*/from",
        },
    }
}

fn forge_kind_str(kind: ForgeKind) -> &'static str {
    match kind {
        ForgeKind::GitHub => "github",
        ForgeKind::GitLab => "gitlab",
        ForgeKind::Bitbucket => "bitbucket",
    }
}

fn default_cache_root() -> Result<PathBuf, CommandError> {
    crate::tool_config::default_cache_dir()
        .ok_or_else(|| CommandError::from("Waylode cache directory is unavailable"))
}

/// Computes a deterministic, collision-checked mirror layout bound to the
/// primary repository's canonical `git_common_dir`.
fn resolve_mirror_layout(repo_path: &str, cache_root: &Path) -> Result<MirrorLayout, CommandError> {
    let primary_repo = validate_repo(repo_path)?;
    refuse_partial_clone(&primary_repo)?;

    let common_dir = resolve_git_common_dir(&primary_repo)?;
    let canonical_common_dir = common_dir.canonicalize().unwrap_or(common_dir);
    let primary_objects_dir = canonical_common_dir.join("objects");
    if !primary_objects_dir.is_absolute() || !primary_objects_dir.is_dir() {
        return Err(CommandError::from(format!(
            "primary object directory is unavailable: {}",
            primary_objects_dir.display()
        )));
    }
    let objects_str = primary_objects_dir.to_string_lossy();
    if objects_str.contains('\n') || objects_str.contains('\r') {
        return Err(CommandError::from(
            "primary object directory path contains newline characters and cannot be written to alternates",
        ));
    }
    if cfg!(windows) && objects_str.contains(';') {
        return Err(CommandError::from(
            "primary object directory path contains ';' and cannot be used with Git alternates on Windows",
        ));
    }

    let mut hasher = Sha256::new();
    hasher.update(canonical_common_dir.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let repo_id: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();

    let mirror_root = cache_root.join(SHADOW_MIRRORS_DIR).join(repo_id);
    let mirror_git_dir = mirror_root.join("mirror.git");
    let index_db_path = mirror_root.join("index.sqlite");

    Ok(MirrorLayout {
        primary_repo,
        canonical_common_dir,
        primary_objects_dir,
        mirror_root,
        mirror_git_dir,
        index_db_path,
    })
}

/// Syncs pull request refs from the primary repository's configured remote into
/// an isolated local shadow bare mirror and indexes multi-signal fingerprints
/// into SQLite WAL.
///
/// Uses Waylode's default per-user cache directory.
pub fn sync_shadow_mirror(
    repo_path: &str,
    options: ShadowMirrorSyncOptions,
) -> Result<ShadowMirrorSyncReport, CommandError> {
    let cache_root = default_cache_root()?;
    sync_shadow_mirror_in_cache(repo_path, &cache_root, options)
}

/// Same as [`sync_shadow_mirror`] with an explicit cache root (used by hermetic
/// integration tests so they never touch the host's user cache directory).
pub fn sync_shadow_mirror_in_cache(
    repo_path: &str,
    cache_root: &Path,
    options: ShadowMirrorSyncOptions,
) -> Result<ShadowMirrorSyncReport, CommandError> {
    let layout = resolve_mirror_layout(repo_path, cache_root)?;
    with_background_processes(|| sync_shadow_mirror_inner(&layout, options))
}

/// Queries tiered semantic duplicate clusters offline from the shadow mirror's
/// SQLite WAL index. Never spawns remote CLI calls or touches primary repo locks.
pub fn query_shadow_mirror_clusters(
    repo_path: &str,
    min_shared_commits: Option<u32>,
) -> Result<ShadowMirrorClusterReport, CommandError> {
    let cache_root = default_cache_root()?;
    query_shadow_mirror_clusters_in_cache(repo_path, &cache_root, min_shared_commits)
}

/// Same as [`query_shadow_mirror_clusters`] with an explicit cache root.
pub fn query_shadow_mirror_clusters_in_cache(
    repo_path: &str,
    cache_root: &Path,
    min_shared_commits: Option<u32>,
) -> Result<ShadowMirrorClusterReport, CommandError> {
    let layout = resolve_mirror_layout(repo_path, cache_root)?;
    let min_shared = usize::try_from(min_shared_commits.unwrap_or(1).max(1)).unwrap_or(1);

    if !layout.index_db_path.is_file() {
        return Ok(ShadowMirrorClusterReport {
            repo_path: layout.primary_repo.to_string_lossy().into_owned(),
            mirror_path: layout.mirror_git_dir.to_string_lossy().into_owned(),
            target_branch: String::new(),
            target_oid: String::new(),
            indexed_pr_count: 0,
            cluster_count: 0,
            exact_patch_id_clusters: 0,
            identical_merged_tree_clusters: 0,
            shared_commit_set_clusters: 0,
            disk_usage_bytes: dir_size_bytes(&layout.mirror_root),
            clusters: Vec::new(),
        });
    }

    let conn = open_index_db(&layout.index_db_path, &layout.canonical_common_dir)?;
    let target_branch = get_meta(&conn, "target_branch")?.unwrap_or_default();
    let target_oid = get_meta(&conn, "target_oid")?.unwrap_or_default();
    let rows = load_all_pr_rows(&conn)?;
    let clusters = build_tiered_clusters(&rows, min_shared);

    let exact_patch_id_clusters = clusters
        .iter()
        .filter(|c| c.tier == ClusterTier::ExactPatchId)
        .count();
    let identical_merged_tree_clusters = clusters
        .iter()
        .filter(|c| c.tier == ClusterTier::IdenticalMergedTree)
        .count();
    let shared_commit_set_clusters = clusters
        .iter()
        .filter(|c| c.tier == ClusterTier::SharedCommitSet)
        .count();

    Ok(ShadowMirrorClusterReport {
        repo_path: layout.primary_repo.to_string_lossy().into_owned(),
        mirror_path: layout.mirror_git_dir.to_string_lossy().into_owned(),
        target_branch,
        target_oid,
        indexed_pr_count: rows.len(),
        cluster_count: clusters.len(),
        exact_patch_id_clusters,
        identical_merged_tree_clusters,
        shared_commit_set_clusters,
        disk_usage_bytes: dir_size_bytes(&layout.mirror_root),
        clusters,
    })
}

/// Builds a strictly dry-run deduplication plan from the offline shadow mirror
/// index for explicit human approval. Executes zero remote mutations.
pub fn export_shadow_mirror_dedup_plan(
    repo_path: &str,
    min_shared_commits: Option<u32>,
) -> Result<ShadowMirrorDedupPlan, CommandError> {
    let cache_root = default_cache_root()?;
    export_shadow_mirror_dedup_plan_in_cache(repo_path, &cache_root, min_shared_commits)
}

/// Same as [`export_shadow_mirror_dedup_plan`] with an explicit cache root.
pub fn export_shadow_mirror_dedup_plan_in_cache(
    repo_path: &str,
    cache_root: &Path,
    min_shared_commits: Option<u32>,
) -> Result<ShadowMirrorDedupPlan, CommandError> {
    let report = query_shadow_mirror_clusters_in_cache(repo_path, cache_root, min_shared_commits)?;
    let mut actions = Vec::with_capacity(report.clusters.len());
    let mut total_candidate_duplicates = 0usize;

    for cluster in &report.clusters {
        if cluster.prs.len() < 2 {
            continue;
        }
        // Choose the lowest PR number (earliest opened) as the canonical PR to keep.
        let mut sorted_nums: Vec<u64> = cluster.prs.iter().map(|p| p.pr_number).collect();
        sorted_nums.sort_unstable();
        let canonical_pr = sorted_nums[0];
        let candidate_duplicate_prs = sorted_nums[1..].to_vec();
        total_candidate_duplicates += candidate_duplicate_prs.len();

        let (suggested_action, confidence, reason) = match cluster.tier {
            ClusterTier::ExactPatchId => (
                "review_and_close_exact_duplicate".to_string(),
                "high".to_string(),
                format!(
                    "Identical canonical git patch-id --stable ({}) across {} PRs",
                    short_oid(&cluster.signal_value),
                    cluster.prs.len()
                ),
            ),
            ClusterTier::IdenticalMergedTree => (
                "review_and_close_context_shifted_duplicate".to_string(),
                "high".to_string(),
                format!(
                    "Different diff contexts produce identical quarantined merge-tree ({}) against {}",
                    short_oid(&cluster.signal_value),
                    if report.target_branch.is_empty() {
                        "target branch"
                    } else {
                        &report.target_branch
                    }
                ),
            ),
            ClusterTier::SharedCommitSet => (
                "review_overlapping_rebased_stack".to_string(),
                if cluster.jaccard_similarity_pct >= 80 {
                    "medium_high".to_string()
                } else {
                    "medium".to_string()
                },
                format!(
                    "Shares {} commit patch-id(s) ({}% Jaccard overlap) indicating a rebased or stacked duplicate",
                    cluster.shared_commit_count, cluster.jaccard_similarity_pct
                ),
            ),
        };

        actions.push(ShadowMirrorDedupAction {
            cluster_id: cluster.cluster_id.clone(),
            tier: cluster.tier,
            canonical_pr,
            candidate_duplicate_prs,
            suggested_action,
            confidence,
            reason,
        });
    }

    Ok(ShadowMirrorDedupPlan {
        repo_path: report.repo_path,
        target_branch: report.target_branch,
        target_oid: report.target_oid,
        dry_run: true,
        requires_human_approval: true,
        remote_mutations_executed: 0,
        total_clusters: actions.len(),
        total_candidate_duplicates,
        actions,
    })
}

fn sync_shadow_mirror_inner(
    layout: &MirrorLayout,
    options: ShadowMirrorSyncOptions,
) -> Result<ShadowMirrorSyncReport, CommandError> {
    let remote_name = options
        .remote_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("origin")
        .to_string();
    let max_prs = options
        .max_prs
        .unwrap_or(DEFAULT_MAX_PR_REFS)
        .clamp(1, HARD_MAX_PR_REFS) as usize;
    let max_cache_bytes = options.max_cache_bytes.unwrap_or(DEFAULT_MAX_CACHE_BYTES);

    // Read remote URL and default branch from the primary repo (read-only).
    let remote_url = git_text(&layout.primary_repo, &["remote", "get-url", &remote_name])?
        .trim()
        .to_string();
    if remote_url.is_empty() {
        return Err(CommandError::from(format!(
            "remote '{remote_name}' has no configured URL"
        )));
    }

    let forge_kind = options.forge_kind.unwrap_or_else(|| {
        let self_hosted = configured_self_hosted_gitlab_hosts();
        classify_remote_url(&remote_url, &self_hosted)
            .map(|r| r.kind)
            .unwrap_or(ForgeKind::GitHub)
    });
    let ref_pattern = forge_ref_pattern(forge_kind);

    let target_branch = match options
        .target_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(branch) => branch.to_string(),
        None => detect_target_branch(&layout.primary_repo),
    };

    // Provision or verify alternates health; rebuild cleanly if primary GC/repack broke objects.
    let (mut conn, recovered_from_gc, rebuilt_count) = ensure_healthy_mirror(layout)?;

    // Fetch target base branch into `refs/shadow/base/<target_branch>` inside the shadow mirror.
    let target_ref_local = format!("refs/shadow/base/{target_branch}");
    let target_refspec = format!("+refs/heads/{target_branch}:{target_ref_local}");
    let _ = git_with_timeout(
        &layout.mirror_git_dir,
        &[
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            &remote_url,
            &target_refspec,
        ],
        NETWORK_TIMEOUT,
    );

    let target_oid =
        resolve_target_oid(&layout.mirror_git_dir, &layout.primary_repo, &target_branch)?;

    // Discover remote PR refs via `ls-remote` inside the shadow mirror.
    let ls_out = git_with_timeout(
        &layout.mirror_git_dir,
        &["ls-remote", &remote_url, ref_pattern.ls_remote_pattern],
        NETWORK_TIMEOUT,
    )?;
    let ls_text = String::from_utf8_lossy(&ls_out);

    let mut discovered: Vec<(u64, String, String)> = Vec::new();
    for line in ls_text.lines() {
        let mut parts = line.split_whitespace();
        let Some(oid) = parts.next() else { continue };
        let Some(ref_name) = parts.next() else {
            continue;
        };
        if !is_hex_oid(oid) {
            continue;
        }
        if let Some(pr_num) = parse_pr_number(ref_name, ref_pattern) {
            discovered.push((pr_num, ref_name.to_string(), oid.to_string()));
        }
    }
    // Sort newest PR numbers first so caps retain the most recent PRs.
    discovered.sort_by_key(|a| std::cmp::Reverse(a.0));
    let truncated = discovered.len() > max_prs;
    if discovered.len() > max_prs {
        discovered.truncate(max_prs);
    }

    // Load currently indexed PRs to avoid re-fetching/re-indexing unchanged tips.
    let existing_rows = load_all_pr_rows(&conn)?;
    let existing_by_pr: HashMap<u64, IndexedPrRow> = existing_rows
        .into_iter()
        .map(|row| (row.pr_number, row))
        .collect();

    let mut errors: Vec<String> = Vec::new();
    let mut fetched_refs = 0usize;

    // Fetch PR refs in bounded batches into `refs/shadow/pr/<num>`.
    for chunk in discovered.chunks(FETCH_BATCH_SIZE) {
        let refspecs: Vec<String> = chunk
            .iter()
            .map(|(pr_num, remote_ref, _)| format!("+{remote_ref}:refs/shadow/pr/{pr_num}"))
            .collect();
        let mut args: Vec<&str> = Vec::with_capacity(5 + refspecs.len());
        args.extend_from_slice(&["fetch", "--no-tags", "--no-recurse-submodules", &remote_url]);
        for spec in &refspecs {
            args.push(spec.as_str());
        }
        match git_with_timeout(&layout.mirror_git_dir, &args, NETWORK_TIMEOUT) {
            Ok(_) => {
                fetched_refs += chunk.len();
            }
            Err(err) => {
                errors.push(format!("batch fetch failed: {}", err.message()));
            }
        }
    }

    // Remove index rows for PRs no longer present on the remote.
    let active_pr_nums: HashSet<u64> = discovered.iter().map(|(n, _, _)| *n).collect();
    let mut stale_prs: Vec<u64> = existing_by_pr
        .keys()
        .copied()
        .filter(|n| !active_pr_nums.contains(n))
        .collect();
    stale_prs.sort_unstable();
    let mut pruned_refs = 0usize;
    for stale_num in stale_prs {
        let local_ref = format!("refs/shadow/pr/{stale_num}");
        let _ = git_captured(&layout.mirror_git_dir, &["update-ref", "-d", &local_ref]);
        let _ = conn.execute(
            "DELETE FROM pr_signals WHERE pr_number = ?1",
            params![stale_num as i64],
        );
        pruned_refs += 1;
    }

    // Open one quarantined merge-tree stream for the entire indexing batch so
    // speculative merge trees never pollute even the shadow mirror's ODB.
    let batch_deadline = Instant::now() + MERGE_TREE_BATCH_BUDGET;
    let mut merge_stream =
        ObjectQuarantine::open_stream(&layout.mirror_git_dir, batch_deadline).ok();

    let mut indexed_prs = 0usize;
    let mut skipped_unchanged_prs = 0usize;
    let now_ms = unix_now_ms();

    for (pr_num, _remote_ref, _remote_oid) in &discovered {
        let local_ref = format!("refs/shadow/pr/{pr_num}");
        let head_oid = match git_captured(
            &layout.mirror_git_dir,
            &["rev-parse", "--verify", &local_ref],
        ) {
            Ok(run) if run.success => String::from_utf8_lossy(&run.stdout).trim().to_string(),
            _ => continue,
        };
        if !is_hex_oid(&head_oid) {
            continue;
        }

        if let Some(prev) = existing_by_pr.get(pr_num) {
            if prev.head_oid == head_oid && prev.base_oid == target_oid {
                skipped_unchanged_prs += 1;
                continue;
            }
        }

        match index_single_pr(
            &layout.mirror_git_dir,
            *pr_num,
            &local_ref,
            &head_oid,
            &target_oid,
            &mut merge_stream,
            batch_deadline,
        ) {
            Ok(row) => {
                upsert_pr_row(&conn, &row, now_ms)?;
                indexed_prs += 1;
            }
            Err(err) => {
                errors.push(format!("PR #{pr_num} index failed: {}", err.message()));
            }
        }
    }
    drop(merge_stream);

    // Enforce disk-space budget inside the shadow mirror cache.
    pruned_refs += enforce_disk_budget(layout, &mut conn, max_cache_bytes, max_prs)?;

    // Record mirror metadata and primary pack fingerprint for future GC detection.
    let pack_fp = primary_pack_fingerprint(&layout.primary_objects_dir);
    set_meta(
        &conn,
        "canonical_common_dir",
        &layout.canonical_common_dir.to_string_lossy(),
    )?;
    set_meta(
        &conn,
        "primary_objects_dir",
        &layout.primary_objects_dir.to_string_lossy(),
    )?;
    set_meta(&conn, "forge_kind", forge_kind_str(forge_kind))?;
    set_meta(&conn, "remote_name", &remote_name)?;
    set_meta(&conn, "target_branch", &target_branch)?;
    set_meta(&conn, "target_oid", &target_oid)?;
    set_meta(&conn, "primary_pack_fp", &pack_fp)?;
    set_meta(&conn, "last_sync_at_ms", &now_ms.to_string())?;
    set_meta(&conn, "rebuilt_count", &rebuilt_count.to_string())?;

    let disk_usage_bytes = dir_size_bytes(&layout.mirror_root);

    Ok(ShadowMirrorSyncReport {
        repo_path: layout.primary_repo.to_string_lossy().into_owned(),
        mirror_path: layout.mirror_git_dir.to_string_lossy().into_owned(),
        forge_kind: forge_kind_str(forge_kind).to_string(),
        remote_name,
        target_branch,
        target_oid,
        fetched_refs,
        indexed_prs,
        skipped_unchanged_prs,
        pruned_refs,
        recovered_from_gc,
        rebuilt_count,
        disk_usage_bytes,
        max_cache_bytes,
        truncated,
        errors,
    })
}

/// Ensures `layout.mirror_git_dir` exists, points `objects/info/alternates` to
/// the primary repository's objects, and passes alternates integrity checks.
/// If primary GC/repacking invalidated alternates, rebuilds the shadow mirror
/// cleanly without touching the primary repository.
fn ensure_healthy_mirror(layout: &MirrorLayout) -> Result<(Connection, bool, u64), CommandError> {
    fs::create_dir_all(&layout.mirror_root)
        .map_err(|e| CommandError::from(format!("create shadow mirror dir: {e}")))?;

    let mut existing_rebuilt_count = 0u64;
    let mut needs_rebuild = false;
    let mut recovered_from_gc = false;

    if layout.mirror_git_dir.is_dir() && layout.index_db_path.is_file() {
        match open_index_db(&layout.index_db_path, &layout.canonical_common_dir) {
            Ok(conn) => {
                existing_rebuilt_count = get_meta(&conn, "rebuilt_count")?
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0);
                if !is_mirror_alternates_healthy(layout, &conn) {
                    needs_rebuild = true;
                    recovered_from_gc = true;
                } else {
                    return Ok((conn, false, existing_rebuilt_count));
                }
            }
            Err(_) => {
                needs_rebuild = true;
                recovered_from_gc = true;
            }
        }
    } else if layout.mirror_git_dir.exists() {
        needs_rebuild = true;
    }

    if needs_rebuild {
        let _ = fs::remove_dir_all(&layout.mirror_git_dir);
        let _ = fs::remove_file(&layout.index_db_path);
        let _ = fs::remove_file(layout.mirror_root.join("index.sqlite-wal"));
        let _ = fs::remove_file(layout.mirror_root.join("index.sqlite-shm"));
    }

    provision_bare_mirror(layout)?;
    let conn = open_index_db(&layout.index_db_path, &layout.canonical_common_dir)?;
    let new_rebuilt_count = if recovered_from_gc {
        existing_rebuilt_count.saturating_add(1)
    } else {
        existing_rebuilt_count
    };
    set_meta(&conn, "rebuilt_count", &new_rebuilt_count.to_string())?;
    Ok((conn, recovered_from_gc, new_rebuilt_count))
}

fn provision_bare_mirror(layout: &MirrorLayout) -> Result<(), CommandError> {
    let mirror_str = layout.mirror_git_dir.to_string_lossy().into_owned();
    git_global_with_timeout(&["init", "--bare", "--quiet", &mirror_str], DEFAULT_TIMEOUT)?;

    // Strip sample hooks so the shadow bare mirror is strictly inert under `require_git_safe`.
    let hooks_dir = layout.mirror_git_dir.join("hooks");
    if hooks_dir.is_dir() {
        let _ = fs::remove_dir_all(&hooks_dir);
    }

    // Write `objects/info/alternates` pointing to the primary repository's objects directory.
    let info_dir = layout.mirror_git_dir.join("objects").join("info");
    fs::create_dir_all(&info_dir)
        .map_err(|e| CommandError::from(format!("create alternates info dir: {e}")))?;
    let alternates_path = info_dir.join("alternates");
    let mut alternates_content = layout.primary_objects_dir.to_string_lossy().into_owned();
    alternates_content.push('\n');
    fs::write(&alternates_path, alternates_content)
        .map_err(|e| CommandError::from(format!("write shadow alternates: {e}")))?;

    // Disable background auto-gc inside the shadow mirror so pruning is explicit and budgeted.
    let _ = git_captured(&layout.mirror_git_dir, &["config", "gc.auto", "0"]);
    Ok(())
}

/// Verifies that the shadow mirror's `alternates` file still points to the
/// primary objects directory and that indexed objects remain resolvable after
/// any primary GC or repacking.
fn is_mirror_alternates_healthy(layout: &MirrorLayout, conn: &Connection) -> bool {
    let alternates_path = layout
        .mirror_git_dir
        .join("objects")
        .join("info")
        .join("alternates");
    let Ok(alternates_text) = fs::read_to_string(&alternates_path) else {
        return false;
    };
    let expected = layout.primary_objects_dir.to_string_lossy();
    if alternates_text.trim() != expected.as_ref() {
        return false;
    }

    // Check recorded target OID and sample of indexed PR tips/merge-bases.
    let mut oids_to_verify: Vec<String> = Vec::new();
    if let Ok(Some(target_oid)) = get_meta(conn, "target_oid") {
        if is_hex_oid(&target_oid) {
            oids_to_verify.push(target_oid);
        }
    }
    if let Ok(rows) = load_all_pr_rows(conn) {
        for row in rows.iter().take(16) {
            if is_hex_oid(&row.head_oid) {
                oids_to_verify.push(row.head_oid.clone());
            }
            if is_hex_oid(&row.merge_base_oid) {
                oids_to_verify.push(row.merge_base_oid.clone());
            }
        }
    }

    for oid in &oids_to_verify {
        match git_captured(&layout.mirror_git_dir, &["cat-file", "-e", oid]) {
            Ok(run) if run.success => {}
            _ => return false,
        }
    }

    // If primary packfiles changed since last sync (e.g. primary ran `git gc` or `git repack`),
    // run a fast connectivity check across mirror refs to catch any dangling alternate objects.
    let recorded_fp = get_meta(conn, "primary_pack_fp")
        .ok()
        .flatten()
        .unwrap_or_default();
    let current_fp = primary_pack_fingerprint(&layout.primary_objects_dir);
    if !recorded_fp.is_empty() && recorded_fp != current_fp {
        match git_captured(
            &layout.mirror_git_dir,
            &["rev-list", "--objects", "--all", "--quiet"],
        ) {
            Ok(run) if run.success => {}
            _ => return false,
        }
    }

    true
}

/// Computes the three equivalence signals for a single mirrored pull request.
fn index_single_pr(
    mirror_dir: &Path,
    pr_number: u64,
    ref_name: &str,
    head_oid: &str,
    target_oid: &str,
    merge_stream: &mut Option<crate::engine::object_quarantine::MergeTreeStream>,
    deadline: Instant,
) -> Result<IndexedPrRow, CommandError> {
    let mb_run = git_captured(mirror_dir, &["merge-base", target_oid, head_oid])?;
    if !mb_run.success {
        return Ok(IndexedPrRow {
            pr_number,
            ref_name: ref_name.to_string(),
            head_oid: head_oid.to_string(),
            base_oid: target_oid.to_string(),
            merge_base_oid: String::new(),
            canonical_patch_id: None,
            merged_tree_oid: None,
            merge_state: "unknown".to_string(),
            commit_patch_ids: Vec::new(),
            commit_count: 0,
        });
    }
    let merge_base_oid = String::from_utf8_lossy(&mb_run.stdout).trim().to_string();

    // Signal 1: Canonical `git patch-id --stable` of the combined PR diff.
    let diff_run = git_captured(
        mirror_dir,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            &merge_base_oid,
            head_oid,
            "--",
        ],
    )?
    .require_complete("git diff")?;
    let canonical_patch_id = if diff_run.success && !diff_run.stdout.is_empty() {
        compute_patch_ids(mirror_dir, &diff_run.stdout)?
            .into_iter()
            .next()
            .map(|(pid, _)| pid)
    } else {
        None
    };

    // Signal 2: Per-commit `git patch-id --stable` set for rebased/stacked commit detection.
    let range = format!("{merge_base_oid}..{head_oid}");
    let max_arg = format!("--max-count={MAX_COMMITS_PER_PR}");
    let log_run = git_captured(
        mirror_dir,
        &[
            "log",
            "-p",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-merges",
            "--reverse",
            &max_arg,
            &range,
            "--",
        ],
    )?
    .require_complete("git log -p")?;
    let commit_patch_ids: Vec<String> = if log_run.success && !log_run.stdout.is_empty() {
        let unique: BTreeSet<String> = compute_patch_ids(mirror_dir, &log_run.stdout)?
            .into_iter()
            .map(|(pid, _)| pid)
            .collect();
        unique.into_iter().collect()
    } else {
        Vec::new()
    };

    let count_run = git_captured(
        mirror_dir,
        &["rev-list", "--count", "--no-merges", &range, "--"],
    )?;
    let commit_count = if count_run.success {
        String::from_utf8_lossy(&count_run.stdout)
            .trim()
            .parse::<usize>()
            .unwrap_or(commit_patch_ids.len())
    } else {
        commit_patch_ids.len()
    };

    // Signal 3: Quarantined `git merge-tree --write-tree` target tree hash.
    let merge_res = if let Some(stream) = merge_stream.as_mut() {
        stream.merge_tree(target_oid, head_oid)
    } else {
        match ObjectQuarantine::new(mirror_dir) {
            Ok(q) => q.merge_tree(mirror_dir, target_oid, head_oid, deadline),
            Err(e) => Err(e),
        }
    };
    let (merged_tree_oid, merge_state) = match merge_res {
        Ok(MergeOutcome::Clean { tree }) => (Some(tree), "clean".to_string()),
        Ok(MergeOutcome::Conflicted { .. }) => (None, "conflict".to_string()),
        Err(QuarantineError::Unsupported(_)) => (None, "unsupported".to_string()),
        Err(_) => (None, "unknown".to_string()),
    };

    Ok(IndexedPrRow {
        pr_number,
        ref_name: ref_name.to_string(),
        head_oid: head_oid.to_string(),
        base_oid: target_oid.to_string(),
        merge_base_oid,
        canonical_patch_id,
        merged_tree_oid,
        merge_state,
        commit_patch_ids,
        commit_count,
    })
}

fn compute_patch_ids(
    mirror_dir: &Path,
    diff_bytes: &[u8],
) -> Result<Vec<(String, String)>, CommandError> {
    let run = git_captured_with_stdin(mirror_dir, &["patch-id", "--stable"], diff_bytes)?
        .require_complete("git patch-id")?;
    if !run.success {
        return Err(CommandError::from(format!(
            "git patch-id failed: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&run.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?;
            let oid = fields.next()?;
            if is_hex_oid(pid) {
                Some((pid.to_string(), oid.to_string()))
            } else {
                None
            }
        })
        .collect())
}

/// Clusters indexed PR rows offline into three non-redundant equivalence tiers:
/// 1. `ExactPatchId` — identical canonical `git patch-id --stable`.
/// 2. `IdenticalMergedTree` — identical clean `git merge-tree --write-tree` hash
///    when PRs do not all share the same canonical `patch-id` (context-shifted duplicates).
/// 3. `SharedCommitSet` — PRs sharing >= `min_shared_commits` per-commit patch-ids
///    that are not already fully grouped in Tier 1 or Tier 2.
fn build_tiered_clusters(
    rows: &[IndexedPrRow],
    min_shared_commits: usize,
) -> Vec<ShadowMirrorCluster> {
    let mut clusters: Vec<ShadowMirrorCluster> = Vec::new();
    let mut covered_pairs: HashSet<(u64, u64)> = HashSet::new();

    // Tier 1: Exact canonical patch-id.
    let mut by_patch_id: BTreeMap<&str, Vec<&IndexedPrRow>> = BTreeMap::new();
    for row in rows {
        if let Some(ref pid) = row.canonical_patch_id {
            if !pid.is_empty() {
                by_patch_id.entry(pid.as_str()).or_default().push(row);
            }
        }
    }
    for (pid, mut group) in by_patch_id {
        if group.len() < 2 {
            continue;
        }
        group.sort_by_key(|r| r.pr_number);
        mark_pairs_covered(&group, &mut covered_pairs);
        clusters.push(ShadowMirrorCluster {
            cluster_id: format!("exact-{}", short_oid(pid)),
            tier: ClusterTier::ExactPatchId,
            signal_value: pid.to_string(),
            shared_commit_count: group.iter().map(|r| r.commit_count).min().unwrap_or(0),
            jaccard_similarity_pct: 100,
            prs: group.into_iter().map(IndexedPrRow::to_summary).collect(),
        });
    }

    // Tier 2: Identical clean merged-tree hash (catches context-shifted / rebased duplicates).
    let mut by_tree: BTreeMap<&str, Vec<&IndexedPrRow>> = BTreeMap::new();
    for row in rows {
        if row.merge_state == "clean" {
            if let Some(ref tree) = row.merged_tree_oid {
                if !tree.is_empty() {
                    by_tree.entry(tree.as_str()).or_default().push(row);
                }
            }
        }
    }
    for (tree, mut group) in by_tree {
        if group.len() < 2 {
            continue;
        }
        group.sort_by_key(|r| r.pr_number);
        if all_pairs_covered(&group, &covered_pairs) {
            continue;
        }
        mark_pairs_covered(&group, &mut covered_pairs);
        clusters.push(ShadowMirrorCluster {
            cluster_id: format!("tree-{}", short_oid(tree)),
            tier: ClusterTier::IdenticalMergedTree,
            signal_value: tree.to_string(),
            shared_commit_count: group.iter().map(|r| r.commit_count).min().unwrap_or(0),
            jaccard_similarity_pct: 100,
            prs: group.into_iter().map(IndexedPrRow::to_summary).collect(),
        });
    }

    // Tier 3: Shared per-commit patch-id overlap (connected components over pairs with >= min_shared_commits).
    let commit_sets: Vec<HashSet<&str>> = rows
        .iter()
        .map(|r| r.commit_patch_ids.iter().map(String::as_str).collect())
        .collect();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); rows.len()];
    let mut edge_overlap: HashMap<(usize, usize), usize> = HashMap::new();

    for i in 0..rows.len() {
        if commit_sets[i].is_empty() {
            continue;
        }
        for j in (i + 1)..rows.len() {
            if commit_sets[j].is_empty() {
                continue;
            }
            let pair = ordered_pair(rows[i].pr_number, rows[j].pr_number);
            if covered_pairs.contains(&pair) {
                continue;
            }
            let overlap = commit_sets[i].intersection(&commit_sets[j]).count();
            if overlap >= min_shared_commits {
                adj[i].push(j);
                adj[j].push(i);
                edge_overlap.insert((i, j), overlap);
            }
        }
    }

    let mut visited = vec![false; rows.len()];
    for start in 0..rows.len() {
        if visited[start] || adj[start].is_empty() {
            continue;
        }
        let mut stack = vec![start];
        let mut comp = Vec::new();
        visited[start] = true;
        while let Some(u) = stack.pop() {
            comp.push(u);
            for &v in &adj[u] {
                if !visited[v] {
                    visited[v] = true;
                    stack.push(v);
                }
            }
        }
        if comp.len() < 2 {
            continue;
        }
        comp.sort_by_key(|&idx| rows[idx].pr_number);

        // Compute representative shared commit count and average Jaccard overlap.
        let mut union_set: HashSet<&str> = HashSet::new();
        let mut shared_pids: BTreeSet<&str> = BTreeSet::new();
        for &idx in &comp {
            for &pid in &commit_sets[idx] {
                union_set.insert(pid);
            }
        }
        for (k, &idx_a) in comp.iter().enumerate() {
            for &idx_b in &comp[(k + 1)..] {
                for &pid in commit_sets[idx_a].intersection(&commit_sets[idx_b]) {
                    shared_pids.insert(pid);
                }
            }
        }
        let shared_count = shared_pids.len();
        let union_count = union_set.len().max(1);
        let jaccard_pct = ((shared_count * 100) / union_count).min(100) as u8;
        let signal_value = shared_pids
            .iter()
            .next()
            .copied()
            .unwrap_or("shared")
            .to_string();

        let group_rows: Vec<ShadowMirrorPrSummary> =
            comp.iter().map(|&idx| rows[idx].to_summary()).collect();
        let min_pr = group_rows[0].pr_number;
        clusters.push(ShadowMirrorCluster {
            cluster_id: format!("commits-{min_pr}-{}", short_oid(&signal_value)),
            tier: ClusterTier::SharedCommitSet,
            signal_value,
            shared_commit_count: shared_count,
            jaccard_similarity_pct: jaccard_pct,
            prs: group_rows,
        });
    }

    clusters.sort_by(|a, b| {
        a.tier
            .cmp(&b.tier)
            .then_with(|| b.prs.len().cmp(&a.prs.len()))
            .then_with(|| a.cluster_id.cmp(&b.cluster_id))
    });
    clusters
}

fn ordered_pair(a: u64, b: u64) -> (u64, u64) {
    if a <= b {
        (a, b)
    } else {
        (b, a)
    }
}

fn mark_pairs_covered(group: &[&IndexedPrRow], covered: &mut HashSet<(u64, u64)>) {
    for (i, a) in group.iter().enumerate() {
        for b in &group[(i + 1)..] {
            covered.insert(ordered_pair(a.pr_number, b.pr_number));
        }
    }
}

fn all_pairs_covered(group: &[&IndexedPrRow], covered: &HashSet<(u64, u64)>) -> bool {
    for (i, a) in group.iter().enumerate() {
        for b in &group[(i + 1)..] {
            if !covered.contains(&ordered_pair(a.pr_number, b.pr_number)) {
                return false;
            }
        }
    }
    true
}

/// Enforces `max_cache_bytes` and `max_prs` inside the shadow mirror by pruning
/// the oldest PR refs and running a local-only repack (`-l`) + prune so
/// alternate objects in the primary repository are never copied or touched.
fn enforce_disk_budget(
    layout: &MirrorLayout,
    conn: &mut Connection,
    max_cache_bytes: u64,
    max_prs: usize,
) -> Result<usize, CommandError> {
    let mut pruned = 0usize;

    // Step 1: Enforce max PR count.
    let rows = load_all_pr_rows(conn)?;
    if rows.len() > max_prs {
        let mut by_age = rows;
        by_age.sort_by_key(|r| r.pr_number);
        let to_drop = by_age.len() - max_prs;
        for row in by_age.into_iter().take(to_drop) {
            let _ = git_captured(&layout.mirror_git_dir, &["update-ref", "-d", &row.ref_name]);
            let _ = conn.execute(
                "DELETE FROM pr_signals WHERE pr_number = ?1",
                params![row.pr_number as i64],
            );
            pruned += 1;
        }
    }

    // Step 2: Enforce disk byte budget.
    if max_cache_bytes > 0 && dir_size_bytes(&layout.mirror_root) > max_cache_bytes {
        let mut rows = load_all_pr_rows(conn)?;
        rows.sort_by_key(|r| r.pr_number);
        // Prune oldest half of PR refs when over budget, then repack locally.
        let drop_count = (rows.len() / 2).max(1).min(rows.len());
        for row in rows.into_iter().take(drop_count) {
            let _ = git_captured(&layout.mirror_git_dir, &["update-ref", "-d", &row.ref_name]);
            let _ = conn.execute(
                "DELETE FROM pr_signals WHERE pr_number = ?1",
                params![row.pr_number as i64],
            );
            pruned += 1;
        }
        // `-l` keeps repack strictly local to the shadow mirror, never pulling alternate objects.
        let _ = git_captured(&layout.mirror_git_dir, &["repack", "-a", "-d", "-l", "-q"]);
        let _ = git_captured(&layout.mirror_git_dir, &["prune", "--expire=now"]);
    }

    Ok(pruned)
}

fn open_index_db(db_path: &Path, canonical_common_dir: &Path) -> Result<Connection, CommandError> {
    let conn = Connection::open(db_path)
        .map_err(|e| CommandError::from(format!("open shadow mirror index: {e}")))?;
    conn.busy_timeout(INDEX_BUSY_TIMEOUT)
        .map_err(|e| CommandError::from(format!("set busy_timeout: {e}")))?;
    enter_wal(&conn, LEDGER_WAL_PATIENCE)
        .map_err(|e| CommandError::from(format!("enter SQLite WAL mode: {e}")))?;

    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS mirror_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS pr_signals (
            pr_number INTEGER PRIMARY KEY,
            ref_name TEXT NOT NULL,
            head_oid TEXT NOT NULL,
            base_oid TEXT NOT NULL,
            merge_base_oid TEXT NOT NULL,
            canonical_patch_id TEXT,
            merged_tree_oid TEXT,
            merge_state TEXT NOT NULL,
            commit_patch_ids_json TEXT NOT NULL,
            commit_count INTEGER NOT NULL,
            indexed_at_ms INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_pr_signals_patch_id ON pr_signals(canonical_patch_id);
        CREATE INDEX IF NOT EXISTS idx_pr_signals_merged_tree ON pr_signals(merged_tree_oid);",
    )
    .map_err(|e| CommandError::from(format!("init shadow mirror schema: {e}")))?;

    // Guard against any theoretical SHA-256 prefix collision between distinct repositories.
    let expected = canonical_common_dir.to_string_lossy();
    if let Some(stored) = get_meta(&conn, "canonical_common_dir")? {
        if stored != expected.as_ref() {
            return Err(CommandError::from(
                "shadow mirror directory belongs to a different canonical repository",
            ));
        }
    } else {
        set_meta(&conn, "canonical_common_dir", &expected)?;
        set_meta(&conn, "schema_version", &INDEX_SCHEMA_VERSION.to_string())?;
    }

    Ok(conn)
}

fn get_meta(conn: &Connection, key: &str) -> Result<Option<String>, CommandError> {
    conn.query_row(
        "SELECT value FROM mirror_meta WHERE key = ?1",
        params![key],
        |row| row.get(0),
    )
    .optional()
    .map_err(|e| CommandError::from(format!("read mirror_meta '{key}': {e}")))
}

fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<(), CommandError> {
    conn.execute(
        "INSERT INTO mirror_meta(key, value) VALUES(?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map_err(|e| CommandError::from(format!("write mirror_meta '{key}': {e}")))?;
    Ok(())
}

fn upsert_pr_row(conn: &Connection, row: &IndexedPrRow, now_ms: i64) -> Result<(), CommandError> {
    let commit_json = serde_json::to_string(&row.commit_patch_ids)
        .map_err(|e| CommandError::from(format!("serialize commit_patch_ids: {e}")))?;
    conn.execute(
        "INSERT INTO pr_signals (
            pr_number, ref_name, head_oid, base_oid, merge_base_oid,
            canonical_patch_id, merged_tree_oid, merge_state,
            commit_patch_ids_json, commit_count, indexed_at_ms
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
        ON CONFLICT(pr_number) DO UPDATE SET
            ref_name = excluded.ref_name,
            head_oid = excluded.head_oid,
            base_oid = excluded.base_oid,
            merge_base_oid = excluded.merge_base_oid,
            canonical_patch_id = excluded.canonical_patch_id,
            merged_tree_oid = excluded.merged_tree_oid,
            merge_state = excluded.merge_state,
            commit_patch_ids_json = excluded.commit_patch_ids_json,
            commit_count = excluded.commit_count,
            indexed_at_ms = excluded.indexed_at_ms",
        params![
            row.pr_number as i64,
            row.ref_name,
            row.head_oid,
            row.base_oid,
            row.merge_base_oid,
            row.canonical_patch_id,
            row.merged_tree_oid,
            row.merge_state,
            commit_json,
            row.commit_count as i64,
            now_ms,
        ],
    )
    .map_err(|e| CommandError::from(format!("upsert pr_signals: {e}")))?;
    Ok(())
}

fn load_all_pr_rows(conn: &Connection) -> Result<Vec<IndexedPrRow>, CommandError> {
    let mut stmt = conn
        .prepare(
            "SELECT pr_number, ref_name, head_oid, base_oid, merge_base_oid,
                    canonical_patch_id, merged_tree_oid, merge_state,
                    commit_patch_ids_json, commit_count
             FROM pr_signals
             ORDER BY pr_number ASC",
        )
        .map_err(|e| CommandError::from(format!("prepare pr_signals query: {e}")))?;
    let iter = stmt
        .query_map([], |row| {
            let pr_num_i64: i64 = row.get(0)?;
            let commit_json: String = row.get(8)?;
            let commit_count_i64: i64 = row.get(9)?;
            let commit_patch_ids: Vec<String> =
                serde_json::from_str(&commit_json).unwrap_or_default();
            Ok(IndexedPrRow {
                pr_number: u64::try_from(pr_num_i64).unwrap_or(0),
                ref_name: row.get(1)?,
                head_oid: row.get(2)?,
                base_oid: row.get(3)?,
                merge_base_oid: row.get(4)?,
                canonical_patch_id: row.get(5)?,
                merged_tree_oid: row.get(6)?,
                merge_state: row.get(7)?,
                commit_patch_ids,
                commit_count: usize::try_from(commit_count_i64).unwrap_or(0),
            })
        })
        .map_err(|e| CommandError::from(format!("query pr_signals: {e}")))?;

    let mut rows = Vec::new();
    for item in iter {
        rows.push(item.map_err(|e| CommandError::from(format!("read pr_signals row: {e}")))?);
    }
    Ok(rows)
}

fn detect_target_branch(primary_repo: &Path) -> String {
    if let Ok(branch) = git_text(primary_repo, &["symbolic-ref", "--short", "HEAD"]) {
        let trimmed = branch.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    "main".to_string()
}

fn resolve_target_oid(
    mirror_dir: &Path,
    primary_repo: &Path,
    target_branch: &str,
) -> Result<String, CommandError> {
    let shadow_ref = format!("refs/shadow/base/{target_branch}");
    if let Ok(run) = git_captured(mirror_dir, &["rev-parse", "--verify", &shadow_ref]) {
        if run.success {
            let oid = String::from_utf8_lossy(&run.stdout).trim().to_string();
            if is_hex_oid(&oid) {
                return Ok(oid);
            }
        }
    }
    // Fallback to primary repo's local target branch commit (readable via alternates).
    let primary_ref = format!("refs/heads/{target_branch}");
    if let Ok(oid) = git_text(primary_repo, &["rev-parse", "--verify", &primary_ref]) {
        let trimmed = oid.trim();
        if is_hex_oid(trimmed) {
            return Ok(trimmed.to_string());
        }
    }
    let head_oid = git_text(primary_repo, &["rev-parse", "--verify", "HEAD"])?
        .trim()
        .to_string();
    if is_hex_oid(&head_oid) {
        return Ok(head_oid);
    }
    Err(CommandError::from(format!(
        "could not resolve target branch '{target_branch}' commit OID"
    )))
}

fn parse_pr_number(ref_name: &str, pattern: ForgeRefPattern) -> Option<u64> {
    let rest = ref_name.strip_prefix(pattern.prefix)?;
    let num_str = rest.strip_suffix(pattern.suffix)?;
    if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    num_str.parse::<u64>().ok()
}

fn is_hex_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn short_oid(value: &str) -> &str {
    let end = value.len().min(12);
    &value[..end]
}

fn unix_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn primary_pack_fingerprint(objects_dir: &Path) -> String {
    let pack_dir = objects_dir.join("pack");
    let Ok(entries) = fs::read_dir(&pack_dir) else {
        return String::new();
    };
    let mut parts: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let len = e.metadata().ok()?.len();
            Some(format!("{name}:{len}"))
        })
        .collect();
    parts.sort();
    parts.join(",")
}

fn dir_size_bytes(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        total = total.saturating_add(dir_size_bytes(&entry.path()));
    }
    total
}
