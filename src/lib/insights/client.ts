import { invoke } from "../ipc/invoke";
import type { CollisionRadarSnapshot, CollisionRisk, InsightsSnapshot, McpInfo } from "./types";

export function getInsightsSnapshot(repoPath: string): Promise<InsightsSnapshot> {
  return invoke<InsightsSnapshot>("cmd_insights_snapshot", { repoPath });
}

export function getCollisionRisk(repoPath: string): Promise<CollisionRisk> {
  return invoke<CollisionRisk>("cmd_collision_risk", { repoPath });
}

export function getCollisionRadarState(
  repoPath: string,
  refresh = false,
): Promise<CollisionRadarSnapshot> {
  return invoke<CollisionRadarSnapshot>("cmd_collision_radar_state", { repoPath, refresh });
}

export function getMcpInfo(): Promise<McpInfo> {
  return invoke<McpInfo>("cmd_mcp_info");
}
