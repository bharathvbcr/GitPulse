/**
 * Offline PR orchestration IPC client backed by the shared
 * `waylode-pr-orchestration` crate (`stacked_pr`, `pre_review`, `automations`,
 * and DevMap blast-radius `best_of_n`).
 */
import { invoke } from "../ipc/invoke";

export type AcpProvider = "open_code" | "gemini_cli" | "cursor_agent" | "goose" | "antigravity";

export type StackPrState = "not_created" | "draft" | "open" | "merged" | "closed";

export interface StackBranchEntry {
  branch: string;
  parent_branch: string;
  tip_oid: string;
  commits_ahead: number;
  pr_number: number | null;
  pr_url: string | null;
  pr_state: StackPrState;
  title: string;
}

export interface ForceLeasePushStep {
  remote: string;
  branch: string;
  expected_remote_oid: string | null;
  git_args: string[];
}

export interface BranchStackPlan {
  base_branch: string;
  tip_branch: string;
  remote: string;
  entries: StackBranchEntry[];
  push_plan: ForceLeasePushStep[];
  markdown_table: string;
}

export interface RaceCandidateSpecInput {
  candidate_id: string;
  provider: AcpProvider;
  model?: string | null;
}

export interface BestOfNRacePlanPayload {
  race_id: string;
  base_ref: string;
  prompt: string;
  candidates: Array<{
    candidate_id: string;
    provider: AcpProvider;
    branch: string;
    worktree_path: string;
    status: string;
  }>;
}

export interface PreReviewReportPayload {
  branch: string;
  base_oid: string;
  head_oid: string;
  recommendation: string;
  findings: Array<{
    file: string;
    line: number;
    severity: string;
    category: string;
    message: string;
    suggestion?: string | null;
    redacted: boolean;
  }>;
  redactions_applied: number;
}

export interface LoadedAutomationRuleSetPayload {
  scope: string;
  source_path: string;
  raw_sha256: string;
  rules: Array<{
    id: string;
    name: string;
    enabled: boolean;
  }>;
}

export function computeBranchStack(
  repoPath: string,
  baseBranch: string,
  tipBranch: string,
  remote = "origin",
): Promise<BranchStackPlan> {
  return invoke<BranchStackPlan>("cmd_compute_branch_stack", {
    repoPath,
    baseBranch,
    tipBranch,
    remote,
  });
}

export function planBestOfNRace(args: {
  raceId: string;
  repoPath: string;
  baseRef: string;
  prompt: string;
  specs: RaceCandidateSpecInput[];
}): Promise<BestOfNRacePlanPayload> {
  return invoke<BestOfNRacePlanPayload>("cmd_best_of_n_plan", args);
}

export function runPreReviewScan(args: {
  branch: string;
  baseOid: string;
  headOid: string;
  diffText: string;
}): Promise<PreReviewReportPayload> {
  return invoke<PreReviewReportPayload>("cmd_pre_review_scan", args);
}

export function listRepoAutomations(repoPath: string): Promise<LoadedAutomationRuleSetPayload[]> {
  return invoke<LoadedAutomationRuleSetPayload[]>("cmd_automations_list", { repoPath });
}
