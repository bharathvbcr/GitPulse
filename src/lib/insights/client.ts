// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { invoke } from "../ipc/invoke";
import type {
  LaunchPreflightParams,
  LaunchPreflightVerdict,
  WaveBatchPlanParams,
  WaveBatchPlanResult,
} from "./preflightTypes";
import type { CollisionRisk, InsightsSnapshot, McpInfo } from "./types";

export function getInsightsSnapshot(repoPath: string): Promise<InsightsSnapshot> {
  return invoke<InsightsSnapshot>("cmd_insights_snapshot", { repoPath });
}

export function getCollisionRisk(repoPath: string): Promise<CollisionRisk> {
  return invoke<CollisionRisk>("cmd_collision_risk", { repoPath });
}

export function getLaunchPreflight(params: LaunchPreflightParams): Promise<LaunchPreflightVerdict> {
  return invoke<LaunchPreflightVerdict>("cmd_launch_preflight", {
    repoPath: params.repoPath,
    checkoutPath: params.checkoutPath ?? null,
    targetBranch: params.targetBranch ?? null,
    candidateFiles: params.candidateFiles ?? null,
    candidateSymbols: params.candidateSymbols ?? null,
    isolateWorktree: params.isolateWorktree ?? false,
    promptText: params.promptText ?? null,
  });
}

export function planWaveBatch(params: WaveBatchPlanParams): Promise<WaveBatchPlanResult> {
  return invoke<WaveBatchPlanResult>("cmd_plan_wave_batch", {
    repoPath: params.repoPath,
    maxBatchSize: params.maxBatchSize,
    candidates: params.candidates,
  });
}

export function getMcpInfo(): Promise<McpInfo> {
  return invoke<McpInfo>("cmd_mcp_info");
}
