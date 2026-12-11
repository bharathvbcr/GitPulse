import { writable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import type { PolicyVerdict } from "../stores/harnessStore";
import type { ConflictFileKey } from "../diff/conflictProposals";

/**
 * Wire types for the local resumable delivery transaction store
 * (`<git-common-dir>/gitpulse/delivery-state.json`) and guarded ODB proposal
 * verification / CAS landing commands. Mirrors `src-tauri/src/forge/delivery.rs`
 * field for field.
 */

export type ForgeAdapterKind = "github_cli" | "git_push_only";

export type DeliveryStatus =
  | "planned"
  | "in_progress"
  | "paused_for_conflict"
  | "completed"
  | "failed";

export type DeliveryStepStatus =
  | "pending"
  | "ready"
  | "in_progress"
  | "completed"
  | "paused"
  | "failed";

export type ProposalLifecycleState =
  | "pending"
  | "resolved"
  | "verified"
  | "landed"
  | "held";

export interface DeliveryStepState {
  step_number: number;
  key: string;
  label: string;
  status: DeliveryStepStatus;
  detail: string | null;
}

export interface DeliveryBranchItem {
  branch: string;
  parent_branch: string;
  local_oid: string;
  restacked: boolean;
  pushed_oid: string | null;
  push_status: string;
  pr_number: number | null;
  pr_state: string | null;
  pr_base: string | null;
  desired_base: string | null;
  base_updated: boolean;
  policy_allowed: boolean;
  ci_status: string | null;
}

export interface PersistedFileVerdict {
  key: ConflictFileKey;
  origin: string;
  outcome: string;
  hold_reason: string | null;
  resolved_mode: string | null;
}

export interface PersistedVerdictCache {
  verdicts: PersistedFileVerdict[];
  verified_trees: string[];
}

export interface LandDecisionSummary {
  allowed: boolean;
  proposes: boolean;
  reason: string | null;
}

export interface DeliveryProposalState {
  proposal_ref: string;
  branch: string;
  source_commit_oid: string;
  tip_oid: string;
  proposal_commit_oid: string;
  status: ProposalLifecycleState;
  candidate_tree_oid: string | null;
  verified_tree_oid: string | null;
  landed_commit_oid: string | null;
  conflict_keys: ConflictFileKey[];
  land_decision: LandDecisionSummary | null;
  error: string | null;
}

export interface DeliveryTransaction {
  id: string;
  adapter_kind: ForgeAdapterKind;
  adapter_label: string;
  remote: string;
  target_branch: string;
  status: DeliveryStatus;
  current_step: number;
  steps: DeliveryStepState[];
  branches: DeliveryBranchItem[];
  proposals: DeliveryProposalState[];
  verdict_cache: PersistedVerdictCache;
  updated_at: number;
  last_error: string | null;
  refs_synced: boolean;
}

export interface DeliveryPlanRequest {
  target_branch: string | null;
  remote: string | null;
  branches: string[] | null;
}

export interface DeliveryApplyRequest {
  max_step: number | null;
  force_with_lease: boolean | null;
  policy_allows_auto_land: boolean | null;
}

export interface DeliveryApplyOutcome {
  transaction: DeliveryTransaction;
  steps_executed: number[];
  policy: PolicyVerdict;
}

export interface ProposalVerifyOutcome {
  proposal_ref: string;
  candidate_tree_oid: string;
  verified_tree_oid: string;
  verified: boolean;
  land_decision: LandDecisionSummary;
  policy: PolicyVerdict;
}

export interface ProposalLandOutcome {
  proposal_ref: string;
  target_branch: string;
  candidate_tree_oid: string;
  landed_commit_oid: string;
  proposal_dropped: boolean;
  land_decision: LandDecisionSummary;
  policy: PolicyVerdict;
}

export interface ProposalDropOutcome {
  proposal_ref: string;
  dropped: boolean;
  policy: PolicyVerdict;
}

/**
 * Shared handoff store so clicking "Inspect proposal" on a conflicted batch
 * lane in `WorktreesPanel` opens `ConflictEditor` and auto-loads that exact
 * ODB proposal ref.
 */
export const pendingProposalRef = writable<string | null>(null);

export function requestOpenProposal(proposalRef: string): void {
  pendingProposalRef.set(proposalRef);
}

export async function fetchDeliveryStatus(repoPath: string): Promise<DeliveryTransaction> {
  return invoke<DeliveryTransaction>("cmd_delivery_status", { repoPath });
}

export async function planDeliveryTransaction(
  repoPath: string,
  options: { targetBranch?: string | null; remote?: string | null; branches?: string[] | null } = {},
): Promise<DeliveryTransaction> {
  const request: DeliveryPlanRequest = {
    target_branch: options.targetBranch ?? null,
    remote: options.remote ?? null,
    branches: options.branches ?? null,
  };
  return invoke<DeliveryTransaction>("cmd_delivery_plan", { repoPath, request });
}

export async function applyDeliveryTransaction(
  repoPath: string,
  options: {
    maxStep?: number | null;
    forceWithLease?: boolean | null;
    policyAllowsAutoLand?: boolean | null;
  } = {},
): Promise<DeliveryApplyOutcome> {
  const request: DeliveryApplyRequest = {
    max_step: options.maxStep ?? null,
    force_with_lease: options.forceWithLease ?? null,
    policy_allows_auto_land: options.policyAllowsAutoLand ?? null,
  };
  return invoke<DeliveryApplyOutcome>("cmd_delivery_apply", { repoPath, request });
}

export async function verifyConflictProposal(
  repoPath: string,
  proposalRef: string,
  candidateTreeOid?: string | null,
): Promise<ProposalVerifyOutcome> {
  return invoke<ProposalVerifyOutcome>("cmd_verify_conflict_proposal", {
    repoPath,
    proposalRef,
    candidateTreeOid: candidateTreeOid ?? null,
  });
}

export async function landConflictProposal(
  repoPath: string,
  proposalRef: string,
  options: {
    targetBranch?: string | null;
    candidateTreeOid?: string | null;
    policyAllowsAutoLand?: boolean | null;
  } = {},
): Promise<ProposalLandOutcome> {
  return invoke<ProposalLandOutcome>("cmd_land_conflict_proposal", {
    repoPath,
    proposalRef,
    targetBranch: options.targetBranch ?? null,
    candidateTreeOid: options.candidateTreeOid ?? null,
    policyAllowsAutoLand: options.policyAllowsAutoLand ?? null,
  });
}

export async function dropConflictProposal(
  repoPath: string,
  proposalRef: string,
): Promise<ProposalDropOutcome> {
  return invoke<ProposalDropOutcome>("cmd_drop_conflict_proposal", {
    repoPath,
    proposalRef,
  });
}

export function formatAdapterLabel(kind: ForgeAdapterKind): string {
  return kind === "github_cli" ? "GitHub CLI Adapter" : "Git Push-Only Adapter";
}
