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

export interface LaunchPreflightVerdict {
  ok: boolean;
  blocked: boolean;
  degraded: boolean;
  scope_source?: PreflightScopeSource;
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
