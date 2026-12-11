import { invoke } from "../ipc/invoke";
import type { CollisionRisk, EntityCollisionVerdict, InsightsSnapshot, McpInfo } from "./types";

export const MAX_COLLISION_VERDICT_PATHS = 32;

export function getInsightsSnapshot(repoPath: string): Promise<InsightsSnapshot> {
  return invoke<InsightsSnapshot>("cmd_insights_snapshot", { repoPath });
}

export function getCollisionRisk(repoPath: string): Promise<CollisionRisk> {
  return invoke<CollisionRisk>("cmd_collision_risk", { repoPath });
}

export function getCollisionVerdicts(
  repoPath: string,
  paths: string[],
  requestId?: string,
): Promise<EntityCollisionVerdict[]> {
  return invoke<EntityCollisionVerdict[]>("cmd_collision_verdicts", {
    repoPath,
    paths: paths.slice(0, MAX_COLLISION_VERDICT_PATHS),
    ...(requestId ? { requestId } : {}),
  });
}

export function getMcpInfo(): Promise<McpInfo> {
  return invoke<McpInfo>("cmd_mcp_info");
}
