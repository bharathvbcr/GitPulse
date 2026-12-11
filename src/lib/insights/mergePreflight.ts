import { getMergeConflicts, getParallelAgentRadar } from "./client";
import type { MergeConflicts, ParallelAgentRadarReport, SemanticLaneConflict } from "./types";

export interface PreflightOdbConflict {
  other: string;
  paths: string[];
  pathsTotal: number;
}

export interface MergePreflightData {
  radar: ParallelAgentRadarReport | null;
  mergeConflicts: MergeConflicts | null;
  radarError: string | null;
  mergeConflictsError: string | null;
}

export interface MergePreflightSummary {
  csrDegraded: boolean;
  degradedReason: string | null;
  semanticConflicts: SemanticLaneConflict[];
  odbConflicts: PreflightOdbConflict[];
  hasConflicts: boolean;
}

export async function fetchMergePreflight(repoPath: string): Promise<MergePreflightData> {
  const [radarRes, mergeRes] = await Promise.allSettled([
    getParallelAgentRadar(repoPath),
    getMergeConflicts(repoPath),
  ]);
  return {
    radar: radarRes.status === "fulfilled" ? radarRes.value : null,
    mergeConflicts: mergeRes.status === "fulfilled" ? mergeRes.value : null,
    radarError: radarRes.status === "rejected" ? String(radarRes.reason ?? "Radar unavailable") : null,
    mergeConflictsError:
      mergeRes.status === "rejected" ? String(mergeRes.reason ?? "Merge preview unavailable") : null,
  };
}

function matchesAny(value: string | null | undefined, targets: Set<string>): boolean {
  if (!value) return false;
  return targets.has(value);
}

/**
 * Summarizes semantic and pairwise ODB merge conflicts relevant to `branches` and/or `worktreePaths`.
 * Never blocks when the CSR graph is absent or degraded — reports `csrDegraded: true` instead.
 */
export function summarizeMergePreflight(
  data: MergePreflightData | null,
  branches: string[],
  worktreePaths: string[] = [],
): MergePreflightSummary {
  if (!data) {
    return {
      csrDegraded: false,
      degradedReason: null,
      semanticConflicts: [],
      odbConflicts: [],
      hasConflicts: false,
    };
  }
  const branchSet = new Set(branches.filter((b) => b.trim().length > 0));
  const pathSet = new Set(worktreePaths.filter((p) => p.trim().length > 0));
  const hasFilter = branchSet.size > 0 || pathSet.size > 0;

  const csrDegraded = !data.radar || !data.radar.csr_graph_available;
  const degradedReason = data.radarError
    ? "Semantic conflict radar unavailable; falling back to Git merge preview."
    : data.radar && !data.radar.csr_graph_available
      ? "Code map index unavailable; semantic check skipped and falling back to Git merge preview."
      : null;

  const semanticConflicts = (data.radar?.semantic_conflicts ?? []).filter((c) => {
    if (!hasFilter) return true;
    return (
      matchesAny(c.branch_a, branchSet) ||
      matchesAny(c.branch_b, branchSet) ||
      matchesAny(c.worktree_a, pathSet) ||
      matchesAny(c.worktree_b, pathSet)
    );
  });

  const odbConflicts: PreflightOdbConflict[] = [];
  const seenOdb = new Set<string>();

  for (const c of data.radar?.odb_merge_conflicts ?? []) {
    if (c.state !== "conflict") continue;
    const hitA = matchesAny(c.branch_a, branchSet) || matchesAny(c.worktree_a, pathSet);
    const hitB = matchesAny(c.branch_b, branchSet) || matchesAny(c.worktree_b, pathSet);
    if (hasFilter && !hitA && !hitB) continue;
    const other = hitA ? (c.branch_b ?? c.worktree_b) : (c.branch_a ?? c.worktree_a);
    const key = `${other}:${c.paths.join(",")}`;
    if (seenOdb.has(key)) continue;
    seenOdb.add(key);
    odbConflicts.push({ other, paths: c.paths, pathsTotal: c.paths_total });
  }

  for (const item of data.mergeConflicts?.items ?? []) {
    if (item.verdict.state !== "conflict") continue;
    const hitA = matchesAny(item.a_path, pathSet);
    const hitB = matchesAny(item.b_path, pathSet);
    if (hasFilter && !hitA && !hitB) continue;
    const other = hitA ? item.b_path : item.a_path;
    const key = `${other}:${item.verdict.paths.join(",")}`;
    if (seenOdb.has(key)) continue;
    seenOdb.add(key);
    odbConflicts.push({
      other,
      paths: item.verdict.paths,
      pathsTotal: item.verdict.paths_total,
    });
  }

  return {
    csrDegraded,
    degradedReason,
    semanticConflicts,
    odbConflicts,
    hasConflicts: semanticConflicts.length > 0 || odbConflicts.length > 0,
  };
}

export function formatSemanticConflictLines(conflict: SemanticLaneConflict): string[] {
  const lines: string[] = [];
  for (const sym of (conflict.direct_symbols ?? []).slice(0, 4)) {
    lines.push(sym.file_path ? `${sym.qualified_name} (${sym.file_path})` : sym.qualified_name);
  }
  for (const link of (conflict.caller_callee_links ?? []).slice(0, 4)) {
    lines.push(
      `${link.caller_symbol} [${link.caller_file}] -> ${link.callee_symbol} [${link.callee_file}]`,
    );
  }
  if (lines.length === 0) {
    lines.push(
      `${conflict.direct_dirty_node_overlap} direct overlap, ${conflict.caller_callee_linked_nodes} caller/callee link`,
    );
  }
  return lines;
}
