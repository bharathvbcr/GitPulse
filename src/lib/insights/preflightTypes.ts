// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Wire types for `cmd_launch_preflight`, mirroring the Rust structs in
 * `src-tauri/src/engine/agent_bus.rs` field-for-field.
 */

export interface RadarScanError {
  worktree: string;
  error: string;
}

export interface PreflightClaimHit {
  holder: string;
  branch: string;
  overlapping_files: string[];
  overlapping_symbols: string[];
}

export interface PreflightDirtyHit {
  worktree: string;
  branch: string | null;
  paths: string[];
}

export interface PreflightSemanticHit {
  worktree_a: string;
  branch_a: string | null;
  worktree_b: string;
  branch_b: string | null;
  relation: string;
  direct_dirty_node_overlap: number;
  caller_callee_linked_nodes: number;
}

export interface PreflightOdbHit {
  worktree_a: string;
  branch_a: string | null;
  worktree_b: string;
  branch_b: string | null;
  state: string;
  paths: string[];
  paths_total: number;
  reason: string | null;
}

export interface PreflightBranchDivergence {
  branch: string;
  base_branch: string;
  ahead: number;
  behind: number;
  merge_conflicts: string[];
}

export type PreflightScopeSource = "explicit" | "inferred" | "empty";

export type PreflightGateDecision = "allow" | "require_override" | "deny";

export interface LaunchPreflightVerdict {
  ok: boolean;
  blocked: boolean;
  degraded: boolean;
  summary: string;
  offending_paths: string[];
  holding_lanes: string[];
  claim_hits: PreflightClaimHit[];
  dirty_hits: PreflightDirtyHit[];
  semantic_hits: PreflightSemanticHit[];
  odb_hits: PreflightOdbHit[];
  branch_divergence: PreflightBranchDivergence | null;
  csr_graph_available: boolean;
  worktrees_scanned: number;
  worktrees_unscanned: number;
  truncated: boolean;
  scan_errors: RadarScanError[];
  /** Why symbol-level collisions were not checked; does not degrade the verdict. */
  semantic_unchecked?: string;
  scope_source: PreflightScopeSource;
  inferred_files: string[];
  inferred_symbols: string[];
  policy_decision: PreflightGateDecision;
  policy_reason: string | null;
}

export interface LaunchPreflightParams {
  repoPath: string;
  checkoutPath?: string;
  targetBranch?: string;
  candidateFiles?: string[];
  candidateSymbols?: string[];
  isolateWorktree?: boolean;
  promptText?: string;
}

export interface WaveBatchCandidate {
  id: string;
  title: string;
  rank: number;
  files: string[];
  symbols: string[];
}

export interface WaveBatchConflictEdge {
  from_id: string;
  to_id: string;
  kind: string;
  detail: string;
}

export interface WaveBatchDeferred {
  id: string;
  title: string;
  blocked_by_id: string;
  blocked_by_title: string;
  kind: string;
  reason: string;
}

export interface WaveBatchWave {
  wave_index: number;
  candidate_ids: string[];
}

export interface WaveBatchPlanResult {
  chosen_ids: string[];
  waves: WaveBatchWave[];
  deferred: WaveBatchDeferred[];
  edges: WaveBatchConflictEdge[];
  csr_graph_available: boolean;
  degraded: boolean;
  degraded_notice: string | null;
}

export interface WaveBatchPlanParams {
  repoPath: string;
  maxBatchSize: number;
  candidates: WaveBatchCandidate[];
}
