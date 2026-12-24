// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { ToolConfigView } from "../src/lib/tools/externalTools";
import type { LandQueueStatusSnapshot } from "../src/lib/workbench/attemptWorktree";

/**
 * What the Worktrees panel asks about landing and restacking when it opens, for
 * the pages that show it without testing it: an idle queue, the default setting,
 * no earlier restack, and a Git that can restack.
 */
export const restackFixtures = {
  cmd_land_queue_status: (args: { repoPath: string }): LandQueueStatusSnapshot => ({
    repo_path: args.repoPath,
    repo_key: args.repoPath,
    target_branch: "main",
    active: false,
    transition: "idle",
    effective_depth: 1,
    configured_depth: 1,
    governor_clamp_reason: null,
    speculative_train_hits: 0,
    train_invalidations: 0,
    bisection_steps: 0,
    tree_verify_cache_hits: 0,
    cas_attempts: 0,
    slots: [],
    post_land_restack_mode: "suggest",
    timestamp_ms: 0,
  }),
  cmd_tool_config_get: (): ToolConfigView => ({
    config: { version: 1, devmap: {}, manvi: {}, onboarding: { skipped_tools: [], dismissed: true } },
    path: "/fixture/tools.json",
    stale: [],
  }),
  cmd_post_land_restacks: () => [],
  cmd_restack_unavailable: () => null,
};
