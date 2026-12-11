import { invoke } from "../ipc/invoke";
import type {
  CollisionRisk,
  InsightsSnapshot,
  McpInfo,
  MergeConflicts,
  ParallelAgentRadarReport,
} from "./types";

export function getInsightsSnapshot(repoPath: string): Promise<InsightsSnapshot> {
  return invoke<InsightsSnapshot>("cmd_insights_snapshot", { repoPath });
}

export function getCollisionRisk(repoPath: string): Promise<CollisionRisk> {
  return invoke<CollisionRisk>("cmd_collision_risk", { repoPath });
}

export function getParallelAgentRadar(repoPath: string): Promise<ParallelAgentRadarReport> {
  return invoke<ParallelAgentRadarReport>("cmd_parallel_agent_radar", { repoPath });
}

export function getMergeConflicts(repoPath: string): Promise<MergeConflicts> {
  return invoke<MergeConflicts>("cmd_merge_conflicts", { repoPath });
}

export function getMcpInfo(): Promise<McpInfo> {
  return invoke<McpInfo>("cmd_mcp_info");
}
