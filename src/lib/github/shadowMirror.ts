import { invoke } from "$lib/ipc/invoke";

/**
 * Tier of semantic equivalence detected offline across mirrored pull requests.
 * Mirrors `crate::engine::shadow_mirror::ClusterTier`.
 */
export type ClusterTier =
  | "exact_patch_id"
  | "identical_merged_tree"
  | "shared_commit_set";

/**
 * Summary returned after syncing and indexing a repository's shadow bare mirror.
 * Mirrors `crate::engine::shadow_mirror::ShadowMirrorSyncReport`.
 */
export interface ShadowMirrorSyncReport {
  repo_path: string;
  mirror_path: string;
  forge_kind: string;
  remote_name: string;
  target_branch: string;
  target_oid: string;
  fetched_refs: number;
  indexed_prs: number;
  skipped_unchanged_prs: number;
  pruned_refs: number;
  recovered_from_gc: boolean;
  rebuilt_count: number;
  disk_usage_bytes: number;
  max_cache_bytes: number;
  truncated: boolean;
  errors: string[];
}

/**
 * Multi-signal fingerprint stored per mirrored pull request.
 * Mirrors `crate::engine::shadow_mirror::ShadowMirrorPrSummary`.
 */
export interface ShadowMirrorPrSummary {
  pr_number: number;
  ref_name: string;
  head_oid: string;
  merge_base_oid: string;
  canonical_patch_id: string | null;
  merged_tree_oid: string | null;
  merge_state: string;
  commit_count: number;
}

/**
 * A single equivalence cluster discovered offline from the shadow mirror index.
 * Mirrors `crate::engine::shadow_mirror::ShadowMirrorCluster`.
 */
export interface ShadowMirrorCluster {
  cluster_id: string;
  tier: ClusterTier;
  signal_value: string;
  shared_commit_count: number;
  jaccard_similarity_pct: number;
  prs: ShadowMirrorPrSummary[];
}

/**
 * Offline multi-signal clustering report served from the shadow mirror SQLite WAL index.
 * Mirrors `crate::engine::shadow_mirror::ShadowMirrorClusterReport`.
 */
export interface ShadowMirrorClusterReport {
  repo_path: string;
  mirror_path: string;
  target_branch: string;
  target_oid: string;
  indexed_pr_count: number;
  cluster_count: number;
  exact_patch_id_clusters: number;
  identical_merged_tree_clusters: number;
  shared_commit_set_clusters: number;
  disk_usage_bytes: number;
  clusters: ShadowMirrorCluster[];
}

/**
 * One dry-run deduplication recommendation for explicit human review.
 * Mirrors `crate::engine::shadow_mirror::ShadowMirrorDedupAction`.
 */
export interface ShadowMirrorDedupAction {
  cluster_id: string;
  tier: ClusterTier;
  canonical_pr: number;
  candidate_duplicate_prs: number[];
  suggested_action: string;
  confidence: string;
  reason: string;
}

/**
 * Exportable dry-run deduplication plan. Never executes remote closures or merges.
 * Mirrors `crate::engine::shadow_mirror::ShadowMirrorDedupPlan`.
 */
export interface ShadowMirrorDedupPlan {
  repo_path: string;
  target_branch: string;
  target_oid: string;
  dry_run: boolean;
  requires_human_approval: boolean;
  remote_mutations_executed: number;
  total_clusters: number;
  total_candidate_duplicates: number;
  actions: ShadowMirrorDedupAction[];
}

/**
 * Triggers a bounded background shadow-mirror sync for a trusted repository.
 */
export function syncShadowMirror(
  repoPath: string,
  options?: {
    remoteName?: string;
    targetBranch?: string;
    maxPrs?: number;
    maxCacheBytes?: number;
  },
): Promise<ShadowMirrorSyncReport> {
  return invoke<ShadowMirrorSyncReport>("cmd_shadow_mirror_sync", {
    repoPath,
    remoteName: options?.remoteName ?? null,
    targetBranch: options?.targetBranch ?? null,
    maxPrs: options?.maxPrs ?? null,
    maxCacheBytes: options?.maxCacheBytes ?? null,
  });
}

/**
 * Queries tiered duplicate PR clusters offline from the shadow mirror index.
 */
export function loadShadowMirrorClusters(
  repoPath: string,
  minSharedCommits?: number,
): Promise<ShadowMirrorClusterReport> {
  return invoke<ShadowMirrorClusterReport>("cmd_shadow_mirror_clusters", {
    repoPath,
    minSharedCommits: minSharedCommits ?? null,
  });
}

/**
 * Exports a strictly dry-run deduplication plan for explicit human approval.
 */
export function exportShadowMirrorDedupPlan(
  repoPath: string,
  minSharedCommits?: number,
): Promise<ShadowMirrorDedupPlan> {
  return invoke<ShadowMirrorDedupPlan>("cmd_shadow_mirror_dedup_plan", {
    repoPath,
    minSharedCommits: minSharedCommits ?? null,
  });
}
