// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { LaunchPreflightVerdict } from "../src/lib/insights/preflightTypes";

/**
 * What `cmd_launch_preflight` answers when nothing stands in the way: every
 * worktree scanned, no claim, dirty file or merge conflict found, and no task
 * scope to infer (`LaunchPreflightVerdict`, src-tauri/src/engine/agent_bus.rs).
 * Typed against the app, so a field added there fails the type check here.
 */
export function launchPreflightFixture(overrides: Partial<LaunchPreflightVerdict> = {}): LaunchPreflightVerdict {
  return {
    ok: true,
    blocked: false,
    degraded: false,
    summary: "Preflight passed with no detected conflicts.",
    offending_paths: [],
    holding_lanes: [],
    claim_hits: [],
    dirty_hits: [],
    semantic_hits: [],
    odb_hits: [],
    branch_divergence: null,
    csr_graph_available: true,
    worktrees_scanned: 1,
    worktrees_unscanned: 0,
    truncated: false,
    scan_errors: [],
    scope_source: "empty",
    inferred_files: [],
    inferred_symbols: [],
    policy_decision: "allow",
    policy_reason: null,
    ...overrides,
  };
}
