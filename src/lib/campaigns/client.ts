// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { invoke } from "../ipc/invoke";
import type { CompareFiles } from "../diff/compareTypes";
import type { DiffPayload } from "../repos/storeTypes";
import type { AutoResolvedFile } from "../branches/types";
import { withUnseenShown } from "../workbench/postLandRestack";

/** Mirrors Rust campaigns::dag::NodeRole (serde snake_case). */
export type NodeRole = "author" | "verifier";

/**
 * Mirrors Rust campaigns::dag::NodeStatus. The view carries it as a String
 * from status_label (campaigns/commands.rs), spelled like the serde variants,
 * and CampaignsMatrixPanel's statusTone branches on it.
 */
export type NodeStatus = "pending" | "running" | "passed" | "failed" | "blocked" | "cancelled";

/** Mirrors Rust engine::best_of_n::CandidateStatus (as_str matches serde snake_case). */
export type CandidateStatus =
  | "provisioned"
  | "running"
  | "verifying"
  | "completed"
  | "failed"
  | "promoted"
  | "retired";

/** Mirrors Rust engine::best_of_n::RaceStatus (as_str matches serde snake_case). */
export type RaceStatus = "running" | "ready_for_selection" | "promoted" | "cancelled";

export interface CampaignNodeSpec {
  id: string;
  title: string;
  task_id: string | null;
  depends_on: string[];
  launcher: string;
  role: NodeRole;
}

export interface CampaignNodeView {
  id: string;
  title: string;
  task_id: string | null;
  depends_on: string[];
  launcher: string;
  role: NodeRole;
  status: NodeStatus;
  error: string | null;
  branch?: string | null;
  worktree_path?: string | null;
}

export interface CampaignDagView {
  id: string;
  repo_path: string;
  title: string;
  status: string;
  max_parallel: number;
  created_at: string;
  nodes: CampaignNodeView[];
  /** The only branch it can land on; null if none was checked out at creation. */
  target_branch?: string | null;
  /** What landed, what has not and what is kept, in words for the person. */
  notes?: string[];
}

/** Mirrors Rust campaigns::runner::AgreedCampaign. */
export interface AgreedCampaign {
  title: string;
  target_branch: string | null;
  nodes: Pick<CampaignNodeView, "id" | "title" | "launcher" | "role">[];
}

export interface ReplayBundleExport {
  bundle_id: string;
  campaign_id: string;
  node_id: string;
  base_sha: string;
  redacted_secrets_count: number;
  bundle_json: string;
}

/** Mirrors Rust engine::best_of_n::MaviCandidateLauncher::resolve_backend. */
export const BEST_OF_N_PROVIDERS = ["claude", "codex"] as const;

export type BestOfNProvider = (typeof BEST_OF_N_PROVIDERS)[number];

/** Returns true when `value` matches a backend supported by `MaviCandidateLauncher`. */
export function isBestOfNProvider(value: string): value is BestOfNProvider {
  return (BEST_OF_N_PROVIDERS as readonly string[]).includes(value);
}

export interface BestOfNCandidateSpec {
  label: string;
  provider: BestOfNProvider;
  model: string | null;
}

export interface CandidatePromotionState {
  /** True only when the candidate completed and passed CI verification. */
  canPromote: boolean;
  /**
   * True when the candidate finished without passing CI, allowing an explicit
   * user-confirmed override (`requireCiPass: false`). Never true for in-flight,
   * promoted, or retired candidates, or for a run that failed with no CI verdict.
   */
  canOverrideCi: boolean;
  /** Short tooltip explaining why standard promotion is disabled, or null when ready. */
  reason: string | null;
}

/**
 * Mirrors the backend promotion gate in `promote_winner` so the UI disables
 * ineligible candidates up front instead of letting users click through to a
 * rejected or accidental merge.
 */
export function getCandidatePromotionState(candidate: {
  status: CandidateStatus;
  ci_passed: boolean | null;
  own_checks?: string | null;
}): CandidatePromotionState {
  // No override either.
  if (candidate.own_checks) {
    return { canPromote: false, canOverrideCi: false, reason: candidate.own_checks };
  }
  if (candidate.status === "completed") {
    if (candidate.ci_passed === true) {
      return { canPromote: true, canOverrideCi: false, reason: null };
    }
    if (candidate.ci_passed === false) {
      return {
        canPromote: false,
        canOverrideCi: true,
        reason: "CI failed — fix and re-verify, or use Override CI",
      };
    }
    return {
      canPromote: false,
      canOverrideCi: true,
      reason: "Run Verify CI and pass checks before promoting",
    };
  }
  switch (candidate.status) {
    case "provisioned":
      return {
        canPromote: false,
        canOverrideCi: false,
        reason: "Candidate has not started running yet",
      };
    case "running":
      return {
        canPromote: false,
        canOverrideCi: false,
        reason: "Wait for candidate run to finish before promoting",
      };
    case "verifying":
      return {
        canPromote: false,
        canOverrideCi: false,
        reason: "CI verification is currently in progress",
      };
    case "failed":
      // A failed Verify CI also sets this status; a run that failed has no CI verdict.
      if (candidate.ci_passed === false) {
        return {
          canPromote: false,
          canOverrideCi: true,
          reason: "CI failed — fix and re-verify, or use Override CI",
        };
      }
      return {
        canPromote: false,
        canOverrideCi: false,
        reason: "Candidate run failed and cannot be promoted",
      };
    case "promoted":
      return {
        canPromote: false,
        canOverrideCi: false,
        reason: "Candidate has already been promoted",
      };
    case "retired":
      return {
        canPromote: false,
        canOverrideCi: false,
        reason: "Candidate worktree has been retired",
      };
  }
}

/**
 * What a candidate's checks came to. A pass of the affected tests alone warns:
 * it says nothing about the rest of the suite.
 */
export function candidateCiChip(
  candidate: Pick<ComparisonRow, "status" | "ci_passed" | "ci_narrowed" | "own_checks">,
): { label: string; tone: "ok" | "warn" | "danger" | "neutral" } {
  if (candidate.own_checks) return { label: "Not verified", tone: "warn" };
  if (candidate.ci_passed === false) return { label: "CI failed", tone: "danger" };
  if (candidate.ci_passed !== true) return { label: candidate.status, tone: "neutral" };
  return candidate.ci_narrowed
    ? { label: "Affected tests passed", tone: "warn" }
    : { label: "CI passed", tone: "ok" };
}

export interface BestOfNCandidateResult {
  id: string;
  label: string;
  provider: string;
  model: string | null;
  branch: string;
  worktree_path: string;
  status: CandidateStatus;
  ci_passed: boolean | null;
  /** Only the tests its changes reach were run, not the whole suite. */
  ci_narrowed?: boolean;
  /** Why its run is no verdict: it changes what its check runs. */
  own_checks?: string | null;
  /** Why its agent was not given the permission to edit without asking. */
  edits_withheld?: string | null;
  files_changed: number;
  insertions: number;
  deletions: number;
  dirty_files?: number;
  /** The lane's files could not all be looked at, so `dirty_files` may be too low. */
  dirty_unknown?: boolean;
  duration_ms: number;
  cost_usd: number;
  score: number;
  /** Refs that keep the lane's work after it was retired, oldest first. */
  saved_refs?: string[];
  /** Uncommitted and untracked files those refs hold. */
  saved_files?: number;
}

export interface BestOfNRaceView {
  id: string;
  repo_path: string;
  base_oid: string;
  title: string;
  prompt: string;
  status: RaceStatus;
  winner_id: string | null;
  created_at: string;
  candidates: BestOfNCandidateResult[];
}

/** Mirrors Rust engine::worktree::MergeTeardownResult. */
export interface PromotionMergeResult {
  merged: boolean;
  merged_branch: string;
  target_branch: string;
  commits_merged: number;
  before_oid: string;
  after_oid: string | null;
  base_oid: string | null;
  worktree_removed: boolean;
  removal_error: string | null;
  branch_deleted: boolean;
  branch_error: string | null;
  hook_error?: string | null;
  hook_notice?: string | null;
  cleanup_error?: string | null;
  sweep_problems?: string[];
  candidate_oid?: string | null;
  checkout_advanced?: boolean;
  checkout_fallback?: boolean;
  checkout_note?: string | null;
  scan_note?: string | null;
  /** The winner's conflicted files settled by rule; `checkout_note` names the first ones. */
  auto_resolved?: AutoResolvedFile[];
}

/** Mirrors Rust engine::best_of_n::RetiredCandidateOutcome. */
export interface RetiredCandidateOutcome {
  candidate_id: string;
  branch: string;
  worktree_path: string;
  worktree_removed: boolean;
  branch_deleted: boolean;
  error: string | null;
  saved_refs?: string[];
  saved_files?: number;
}

/** Mirrors Rust engine::best_of_n::PromotionReport. */
export interface PromotionReport {
  race_id: string;
  winner_id: string;
  winner_branch: string;
  target_branch: string;
  merge: PromotionMergeResult;
  retired: RetiredCandidateOutcome[];
}

/** Mirrors Rust engine::best_of_n::BestOfNPromoteResponse. */
export interface BestOfNPromoteResponse {
  race: BestOfNRaceView;
  report: PromotionReport;
}

/**
 * Formats a [`PromotionReport`] into a user-facing status notice (with
 * `commits_merged` and target branch) plus an optional warning when
 * `removal_error` or `branch_error` indicates incomplete teardown, the checkout
 * needs a look, or a losing lane could not be retired. `settled` is every file
 * of the winner that was settled by rule; the warning names the first ones.
 */
export function formatPromotionOutcome(
  raceTitle: string,
  report: PromotionReport,
): { notice: string; warning: string | null; settled: AutoResolvedFile[] } {
  const count = report.merge.commits_merged;
  const commitLabel = count === 1 ? "1 commit" : `${count} commits`;
  const notice = `Promoted winner ${report.winner_id} for race "${raceTitle}" (${commitLabel} merged into ${report.target_branch}).`;
  const warnings: string[] = [];
  const removalError = report.merge.removal_error?.trim();
  if (removalError) {
    warnings.push(`Winner worktree kept: ${removalError}`);
  }
  const branchError = report.merge.branch_error?.trim();
  if (branchError) {
    warnings.push(`Branch cleanup warning: ${branchError}`);
  }
  const checkoutNote = report.merge.checkout_note?.trim();
  if (checkoutNote) warnings.push(withUnseenShown(checkoutNote));
  const scanNote = report.merge.scan_note?.trim();
  if (scanNote) warnings.push(scanNote);
  for (const lane of report.retired) {
    if (lane.error) {
      warnings.push(`${lane.candidate_id}: ${lane.error}`);
    }
  }
  const warning = warnings.length > 0 ? warnings.join(" ") : null;
  return { notice, warning, settled: report.merge.auto_resolved ?? [] };
}

/**
 * What the comparison table says about a lane's uncommitted files, or null when
 * it was checked and has none.
 */
export function uncommittedLabel(
  row: Pick<ComparisonRow, "dirty_files" | "dirty_unknown">,
): string | null {
  const count = row.dirty_files ?? 0;
  if (row.dirty_unknown) {
    return count > 0
      ? `At least ${count} uncommitted, not all files could be checked`
      : "Couldn't check for uncommitted files";
  }
  return count > 0 ? `${count} uncommitted` : null;
}

/** Mirrors Rust engine::best_of_n::MIN_RACE_CANDIDATES. */
export const MIN_RACE_CANDIDATES = 2;
/** Mirrors Rust engine::best_of_n::MAX_RACE_CANDIDATES. */
export const MAX_RACE_CANDIDATES = 8;
/** Mirrors Rust engine::best_of_n::BEST_OF_N_UPDATED_EVENT. */
export const BEST_OF_N_UPDATED_EVENT = "best-of-n-updated";
/** Mirrors Rust campaigns::runner::CAMPAIGN_UPDATED_EVENT. */
export const CAMPAIGN_UPDATED_EVENT = "campaign-updated";

/** Mirrors Rust campaigns::runner::CampaignUpdatedEvent. */
export interface CampaignUpdatedEvent {
  repo_path: string;
  campaign: CampaignDagView;
}

/** Mirrors Rust engine::best_of_n::BestOfNUpdatedEvent. */
export interface BestOfNUpdatedEvent {
  repo_path: string;
  race: BestOfNRaceView;
}

export type DedupMatchKind =
  | "patch_id"
  | "type1_exact"
  | "type2_structural"
  | "type3_near_clone";

export interface DedupCluster {
  match_kind: DedupMatchKind;
  deterministic: boolean;
  similarity: number;
  canonical_id: string;
  member_ids: string[];
  patch_id?: string;
  fingerprint_hash?: string;
}

export interface ComparisonRow {
  rank: number;
  candidate_id: string;
  label: string;
  provider: string;
  model: string | null;
  branch: string;
  status: CandidateStatus;
  ci_passed: boolean | null;
  /** Only the tests its changes reach were run, not the whole suite. */
  ci_narrowed?: boolean;
  /** Why its run is no verdict: it changes what its check runs. */
  own_checks?: string | null;
  /** Why its agent was not given the permission to edit without asking. */
  edits_withheld?: string | null;
  ci_summary: string;
  files_changed: number;
  insertions: number;
  deletions: number;
  dirty_files?: number;
  /** The lane's files could not all be looked at, so `dirty_files` may be too low. */
  dirty_unknown?: boolean;
  duration_ms: number;
  cost_usd: number;
  score: number;
  rationale: string;
  duplicate_of?: string;
  duplicate_match_kind?: DedupMatchKind;
}

export interface ComparisonMatrix {
  race_id: string;
  title: string;
  prompt: string;
  recommended_winner_id: string | null;
  tie_break_rule: string;
  rows: ComparisonRow[];
  duplicate_clusters?: DedupCluster[];
}

export function listCampaigns(repoPath: string): Promise<CampaignDagView[]> {
  return invoke<CampaignDagView[]>("cmd_campaign_list", { repoPath });
}

export function createCampaign(
  repoPath: string,
  title: string,
  maxParallel: number,
  nodes: CampaignNodeSpec[],
): Promise<CampaignDagView> {
  return invoke<CampaignDagView>("cmd_campaign_create", {
    repoPath,
    title,
    maxParallel,
    nodes,
  });
}

/**
 * Starts a campaign. Every step's agent runs preapproved, so the backend refuses
 * unless `acknowledged` is the user's explicit consent and `agreed` is still
 * what it would start.
 */
export function startCampaign(
  repoPath: string,
  campaignId: string,
  agreed: AgreedCampaign,
  acknowledged: boolean,
): Promise<CampaignDagView> {
  return invoke<CampaignDagView>("cmd_campaign_start", {
    repoPath,
    campaignId,
    agreed,
    acknowledged,
  });
}

export function cancelCampaign(
  repoPath: string,
  campaignId: string,
  nodeId?: string | null,
): Promise<CampaignDagView> {
  return invoke<CampaignDagView>("cmd_campaign_cancel", {
    repoPath,
    campaignId,
    ...(nodeId ? { nodeId } : {}),
  });
}

/** Fast-forwards the checked-out branch to the verified commit. */
export function landCampaign(repoPath: string, campaignId: string): Promise<CampaignDagView> {
  return invoke<CampaignDagView>("cmd_campaign_land", { repoPath, campaignId });
}

export function exportCampaignReplayBundle(
  repoPath: string,
  campaignId: string,
  nodeId: string,
): Promise<ReplayBundleExport> {
  return invoke<ReplayBundleExport>("cmd_campaign_export_replay", {
    repoPath,
    campaignId,
    nodeId,
  });
}

export function listBestOfNRaces(repoPath: string): Promise<BestOfNRaceView[]> {
  return invoke<BestOfNRaceView[]>("cmd_best_of_n_list", { repoPath });
}

/**
 * Starts a Best-of-N race. Every candidate agent runs in preapproved mode, so
 * the backend refuses the race unless `acknowledged` is the user's explicit
 * consent to this one race.
 */
export function startBestOfNRace(
  repoPath: string,
  title: string,
  prompt: string,
  candidates: BestOfNCandidateSpec[],
  acknowledged: boolean,
): Promise<BestOfNRaceView> {
  return invoke<BestOfNRaceView>("cmd_best_of_n_start", {
    repoPath,
    title,
    prompt,
    candidates,
    acknowledged,
  });
}

export function promoteBestOfNWinner(
  repoPath: string,
  raceId: string,
  candidateId: string,
  requireCiPass?: boolean,
): Promise<BestOfNPromoteResponse> {
  return invoke<BestOfNPromoteResponse>("cmd_best_of_n_promote", {
    repoPath,
    raceId,
    candidateId,
    ...(requireCiPass !== undefined ? { requireCiPass } : {}),
  });
}

export function verifyBestOfNCandidate(
  repoPath: string,
  raceId: string,
  candidateId: string,
): Promise<ComparisonMatrix> {
  return invoke<ComparisonMatrix>("cmd_best_of_n_verify", {
    repoPath,
    raceId,
    candidateId,
  });
}

export function compareBestOfNRace(
  repoPath: string,
  raceId: string,
): Promise<ComparisonMatrix> {
  return invoke<ComparisonMatrix>("cmd_best_of_n_compare", {
    repoPath,
    raceId,
  });
}

export function cancelBestOfNRace(
  repoPath: string,
  raceId: string,
): Promise<BestOfNRaceView> {
  return invoke<BestOfNRaceView>("cmd_best_of_n_cancel", {
    repoPath,
    raceId,
  });
}

export function getBestOfNCandidateCompareFiles(
  repoPath: string,
  from: string,
  to: string,
  worktreePath?: string,
): Promise<CompareFiles> {
  return invoke<CompareFiles>("cmd_get_compare_files", {
    repoPath,
    from,
    to,
    ...(worktreePath ? { worktreePath } : {}),
  });
}

export function getBestOfNCandidateCompareDiff(
  repoPath: string,
  from: string,
  to: string,
  filePath?: string,
  worktreePath?: string,
): Promise<DiffPayload> {
  return invoke<DiffPayload>("cmd_get_compare_diff", {
    repoPath,
    from,
    to,
    ...(filePath ? { filePath } : {}),
    ...(worktreePath ? { worktreePath } : {}),
  });
}

/**
 * Computes topological columns (layers) for a campaign DAG and reports any
 * cycles or missing dependencies without looping infinitely.
 */
export function computeCampaignDagLayers(nodes: readonly CampaignNodeView[]): {
  layers: CampaignNodeView[][];
  hasCycle: boolean;
  missingDeps: string[];
} {
  const byId = new Map<string, CampaignNodeView>();
  for (const n of nodes) byId.set(n.id, n);

  const missingDeps: string[] = [];
  const depth = new Map<string, number>();
  const visiting = new Set<string>();
  let hasCycle = false;

  function visit(id: string): number {
    if (depth.has(id)) return depth.get(id)!;
    if (visiting.has(id)) {
      hasCycle = true;
      return 0;
    }
    visiting.add(id);
    const node = byId.get(id);
    let maxParent = -1;
    for (const dep of node?.depends_on ?? []) {
      if (!byId.has(dep)) {
        missingDeps.push(`${id}->${dep}`);
        continue;
      }
      maxParent = Math.max(maxParent, visit(dep));
    }
    visiting.delete(id);
    const d = maxParent + 1;
    depth.set(id, d);
    return d;
  }

  for (const n of nodes) visit(n.id);

  const layerBuckets = new Map<number, CampaignNodeView[]>();
  for (const n of nodes) {
    const d = depth.get(n.id) ?? 0;
    const bucket = layerBuckets.get(d);
    if (bucket) bucket.push(n);
    else layerBuckets.set(d, [n]);
  }
  const layers = [...layerBuckets.entries()]
    .sort((a, b) => a[0] - b[0])
    .map(([, items]) => items);

  return { layers, hasCycle, missingDeps };
}

export function formatDurationMs(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return "—";
  if (ms < 1000) return `${Math.round(ms)}ms`;
  return `${(ms / 1000).toFixed(1)}s`;
}

/**
 * Normalizes candidate specifications before invoking `startBestOfNRace`,
 * trimming labels, trimming/lowercasing and validating providers against
 * `BEST_OF_N_PROVIDERS` (matching `MaviCandidateLauncher::resolve_backend`),
 * and converting blank model strings to `null`.
 */
export function normalizeCandidateSpecs(
  specs: readonly { label: string; provider: string; model: string | null }[],
): BestOfNCandidateSpec[] {
  return specs.map((spec) => {
    const trimmedModel = spec.model?.trim() ?? "";
    const normalizedProvider = spec.provider.trim().toLowerCase();
    if (!isBestOfNProvider(normalizedProvider)) {
      throw new Error(
        `Unsupported Best-of-N provider "${spec.provider.trim() || "(empty)"}". Supported providers: ${BEST_OF_N_PROVIDERS.join(", ")}.`,
      );
    }
    return {
      label: spec.label.trim(),
      provider: normalizedProvider,
      model: trimmedModel.length > 0 ? trimmedModel : null,
    };
  });
}

/**
 * Applies a pushed `CampaignDagView` update to the current campaign list in
 * place, or prepends the campaign if it was not yet present.
 */
export function applyCampaignUpdate(
  campaigns: readonly CampaignDagView[],
  updated: CampaignDagView,
): CampaignDagView[] {
  let matched = false;
  const next = campaigns.map((campaign) => {
    if (campaign.id !== updated.id) return campaign;
    matched = true;
    return updated;
  });
  return matched ? next : [updated, ...next];
}

/**
 * Applies a pushed `BestOfNRaceView` update to the current race list in place,
 * or prepends the race if it was not yet present.
 */
export function applyBestOfNRaceUpdate(
  races: readonly BestOfNRaceView[],
  updated: BestOfNRaceView,
): BestOfNRaceView[] {
  let matched = false;
  const next = races.map((race) => {
    if (race.id !== updated.id) return race;
    matched = true;
    return updated;
  });
  return matched ? next : [updated, ...next];
}

/**
 * Keeps an existing cached `ComparisonMatrix` aligned with pushed candidate
 * status/metric updates until `compareBestOfNRace` returns fresh rankings.
 */
export function syncMatrixWithRaceUpdate(
  matrices: Readonly<Record<string, ComparisonMatrix>>,
  updated: BestOfNRaceView,
): Record<string, ComparisonMatrix> {
  const existing = matrices[updated.id];
  if (!existing) return { ...matrices };
  const byId = new Map(updated.candidates.map((cand) => [cand.id, cand]));
  return {
    ...matrices,
    [updated.id]: {
      ...existing,
      rows: existing.rows.map((row) => {
        const cand = byId.get(row.candidate_id);
        if (!cand) return row;
        return {
          ...row,
          status: cand.status,
          ci_passed: cand.ci_passed,
          ci_narrowed: cand.ci_narrowed,
          own_checks: cand.own_checks,
          edits_withheld: cand.edits_withheld,
          files_changed: cand.files_changed,
          insertions: cand.insertions,
          deletions: cand.deletions,
          dirty_files: cand.dirty_files ?? row.dirty_files ?? 0,
          dirty_unknown: cand.dirty_unknown ?? row.dirty_unknown ?? false,
          duration_ms: cand.duration_ms,
          cost_usd: cand.cost_usd,
          score: cand.score,
        };
      }),
    },
  };
}
