import { invoke } from "../ipc/invoke";

export type CampaignNodeRole = "author" | "verifier";

export interface CampaignNodeSpec {
  id: string;
  title: string;
  task_id: string | null;
  depends_on: string[];
  launcher: string;
  role: CampaignNodeRole;
}

export interface CampaignNodeView {
  id: string;
  title: string;
  task_id: string | null;
  depends_on: string[];
  launcher: string;
  role: string;
  status: string;
  error: string | null;
}

export interface CampaignDagView {
  id: string;
  repo_path: string;
  title: string;
  status: string;
  max_parallel: number;
  created_at: string;
  nodes: CampaignNodeView[];
}

export interface ReplayBundleExport {
  bundle_id: string;
  campaign_id: string;
  node_id: string;
  base_sha: string;
  redacted_secrets_count: number;
  bundle_json: string;
}

export interface BestOfNCandidateSpec {
  label: string;
  provider: string;
  model: string | null;
}

export interface BestOfNCandidateResult {
  id: string;
  label: string;
  provider: string;
  model: string | null;
  branch: string;
  worktree_path: string;
  status: string;
  ci_passed: boolean | null;
  files_changed: number;
  insertions: number;
  deletions: number;
  duration_ms: number;
  cost_usd: number;
  score: number;
}

export interface BestOfNRaceView {
  id: string;
  repo_path: string;
  title: string;
  prompt: string;
  status: string;
  winner_id: string | null;
  created_at: string;
  candidates: BestOfNCandidateResult[];
}

export function listCampaigns(repoPath: string): Promise<CampaignDagView[]> {
  return invoke<CampaignDagView[]>("cmd_campaign_list", { repoPath });
}

export function createCampaign(
  repoPath: string,
  title: string,
  maxParallel: number,
  nodes: CampaignNodeSpec[],
): Promise<CampaignDagView> {
  return invoke<CampaignDagView>("cmd_campaign_create", {
    repoPath,
    title,
    maxParallel,
    nodes,
  });
}

export function exportCampaignReplayBundle(
  repoPath: string,
  campaignId: string,
  nodeId: string,
): Promise<ReplayBundleExport> {
  return invoke<ReplayBundleExport>("cmd_campaign_export_replay", {
    repoPath,
    campaignId,
    nodeId,
  });
}

export function listBestOfNRaces(repoPath: string): Promise<BestOfNRaceView[]> {
  return invoke<BestOfNRaceView[]>("cmd_best_of_n_list", { repoPath });
}

export function startBestOfNRace(
  repoPath: string,
  title: string,
  prompt: string,
  candidates: BestOfNCandidateSpec[],
): Promise<BestOfNRaceView> {
  return invoke<BestOfNRaceView>("cmd_best_of_n_start", {
    repoPath,
    title,
    prompt,
    candidates,
  });
}

export function promoteBestOfNWinner(
  repoPath: string,
  raceId: string,
  candidateId: string,
): Promise<BestOfNRaceView> {
  return invoke<BestOfNRaceView>("cmd_best_of_n_promote", {
    repoPath,
    raceId,
    candidateId,
  });
}

/**
 * Computes topological columns (layers) for a campaign DAG and reports any
 * cycles or missing dependencies without looping infinitely.
 */
export function computeCampaignDagLayers(nodes: readonly CampaignNodeView[]): {
  layers: CampaignNodeView[][];
  hasCycle: boolean;
  missingDeps: string[];
} {
  const byId = new Map<string, CampaignNodeView>();
  for (const n of nodes) byId.set(n.id, n);

  const missingDeps: string[] = [];
  const depth = new Map<string, number>();
  const visiting = new Set<string>();
  let hasCycle = false;

  function visit(id: string): number {
    if (depth.has(id)) return depth.get(id)!;
    if (visiting.has(id)) {
      hasCycle = true;
      return 0;
    }
    visiting.add(id);
    const node = byId.get(id);
    let maxParent = -1;
    for (const dep of node?.depends_on ?? []) {
      if (!byId.has(dep)) {
        missingDeps.push(`${id}->${dep}`);
        continue;
      }
      maxParent = Math.max(maxParent, visit(dep));
    }
    visiting.delete(id);
    const d = maxParent + 1;
    depth.set(id, d);
    return d;
  }

  for (const n of nodes) visit(n.id);

  const layerBuckets = new Map<number, CampaignNodeView[]>();
  for (const n of nodes) {
    const d = depth.get(n.id) ?? 0;
    const bucket = layerBuckets.get(d);
    if (bucket) bucket.push(n);
    else layerBuckets.set(d, [n]);
  }
  const layers = [...layerBuckets.entries()]
    .sort((a, b) => a[0] - b[0])
    .map(([, items]) => items);

  return { layers, hasCycle, missingDeps };
}

export function formatDurationMs(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return "—";
  if (ms < 1000) return `${Math.round(ms)}ms`;
  return `${(ms / 1000).toFixed(1)}s`;
}
