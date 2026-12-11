/**
 * Pure filtering and formatting helpers for merge preflight warnings in
 * `MergeBranchDialog.svelte` and `WorktreesPanel.svelte`.
 */

import type {
  MergeConflicts,
  OdbPairConflict,
  ParallelAgentRadarReport,
  PairVerdict,
  SemanticConflictSymbol,
  SemanticLaneConflict,
} from "./types";

export interface PreflightSummary {
  semanticConflicts: SemanticLaneConflict[];
  mergeTreeConflicts: Array<{
    labelA: string;
    labelB: string;
    paths: string[];
    pathsTotal: number;
    state: "conflict" | "unknown";
    reason: string | null;
  }>;
  csrDegraded: boolean;
  csrDegradedNotice: string | null;
  hasWarnings: boolean;
}

export function formatSemanticSymbol(entry: SemanticConflictSymbol): string {
  const lhs = entry.symbol ? `${entry.file_path}::${entry.symbol}` : entry.file_path;
  if (entry.related_file_path) {
    const rhs = entry.related_symbol
      ? `${entry.related_file_path}::${entry.related_symbol}`
      : entry.related_file_path;
    return `${lhs} -> ${rhs}`;
  }
  return lhs;
}

export function formatSemanticConflictLine(conflict: SemanticLaneConflict): string {
  const peerA = conflict.branch_a || shortPath(conflict.worktree_a);
  const peerB = conflict.branch_b || shortPath(conflict.worktree_b);
  const relation = conflict.relation === "same_csr_node" ? "shared symbol" : "1-hop caller/callee";
  const detail =
    conflict.symbols.length > 0
      ? conflict.symbols.slice(0, 3).map(formatSemanticSymbol).join(", ")
      : conflict.files.length > 0
        ? conflict.files.slice(0, 3).join(", ")
        : `${conflict.direct_dirty_node_overlap} direct / ${conflict.caller_callee_linked_nodes} linked`;
  return `${peerA} ↔ ${peerB} (${relation}): ${detail}`;
}

function shortPath(p: string): string {
  const parts = p.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] || p;
}

function normalizeBranch(branch: string | null | undefined): string {
  if (!branch) return "";
  return branch.replace(/^refs\/heads\//, "").replace(/^origin\//, "").trim();
}

function mergeTreePairsFrom(
  radar: ParallelAgentRadarReport | null,
  mergeConflicts: MergeConflicts | null,
  matchesPair: (pair: {
    pathA: string;
    pathB: string;
    branchA: string | null;
    branchB: string | null;
    headA?: string;
    headB?: string;
  }) => boolean,
): PreflightSummary["mergeTreeConflicts"] {
  const out: PreflightSummary["mergeTreeConflicts"] = [];
  const seen = new Set<string>();

  const pushUnique = (
    pathA: string,
    pathB: string,
    labelA: string,
    labelB: string,
    paths: string[],
    pathsTotal: number,
    state: "conflict" | "unknown",
    reason: string | null,
  ) => {
    const key = [pathA, pathB].sort().join("\0") + `\0${state}`;
    if (seen.has(key)) return;
    seen.add(key);
    out.push({ labelA, labelB, paths, pathsTotal, state, reason });
  };

  if (mergeConflicts?.items) {
    for (const item of mergeConflicts.items as PairVerdict[]) {
      if (item.verdict.state === "clean") continue;
      if (
        !matchesPair({
          pathA: item.a_path,
          pathB: item.b_path,
          branchA: null,
          branchB: null,
          headA: item.a_head,
          headB: item.b_head,
        })
      ) {
        continue;
      }
      pushUnique(
        item.a_path,
        item.b_path,
        shortPath(item.a_path),
        shortPath(item.b_path),
        item.verdict.state === "conflict" ? item.verdict.paths : [],
        item.verdict.state === "conflict" ? item.verdict.paths_total : 0,
        item.verdict.state,
        item.verdict.state === "unknown" ? item.verdict.reason : null,
      );
    }
  }

  if (radar?.odb_merge_conflicts) {
    for (const item of radar.odb_merge_conflicts as OdbPairConflict[]) {
      if (item.state !== "conflict" && item.state !== "unknown") continue;
      if (
        !matchesPair({
          pathA: item.worktree_a,
          pathB: item.worktree_b,
          branchA: item.branch_a,
          branchB: item.branch_b,
        })
      ) {
        continue;
      }
      pushUnique(
        item.worktree_a,
        item.worktree_b,
        item.branch_a || shortPath(item.worktree_a),
        item.branch_b || shortPath(item.worktree_b),
        item.paths,
        item.paths_total,
        item.state === "conflict" ? "conflict" : "unknown",
        item.reason,
      );
    }
  }

  return out;
}

/**
 * Summarizes semantic and pairwise merge-tree conflicts relevant to merging
 * `sourceBranch` (and optional `sourceOid`) into `targetBranch`.
 */
export function summarizeBranchMergePreflight(
  radar: ParallelAgentRadarReport | null,
  mergeConflicts: MergeConflicts | null,
  sourceBranch: string,
  targetBranch: string | null,
  sourceOid?: string | null,
): PreflightSummary {
  const normSource = normalizeBranch(sourceBranch);
  const normTarget = normalizeBranch(targetBranch);

  const semanticConflicts = (radar?.semantic_conflicts ?? []).filter((c) => {
    const a = normalizeBranch(c.branch_a);
    const b = normalizeBranch(c.branch_b);
    return a === normSource || b === normSource || (normTarget !== "" && (a === normTarget || b === normTarget));
  });

  const mergeTreeConflicts = mergeTreePairsFrom(radar, mergeConflicts, (pair) => {
    const a = normalizeBranch(pair.branchA);
    const b = normalizeBranch(pair.branchB);
    if (a === normSource || b === normSource) return true;
    if (sourceOid && (pair.headA === sourceOid || pair.headB === sourceOid)) return true;
    return false;
  });

  const csrDegraded = radar !== null && !radar.csr_graph_available;
  const csrDegradedNotice = csrDegraded
    ? "Code map (CSR) is unavailable or stale — semantic conflict detection is degraded, but git merge-tree checks still apply."
    : null;

  return {
    semanticConflicts,
    mergeTreeConflicts,
    csrDegraded,
    csrDegradedNotice,
    hasWarnings: semanticConflicts.length > 0 || mergeTreeConflicts.length > 0 || csrDegraded,
  };
}

/**
 * Summarizes semantic and pairwise merge-tree conflicts involving any of the
 * selected worktree paths / branches (for single or batch landing in WorktreesPanel).
 */
export function summarizeWorktreeSelectionPreflight(
  radar: ParallelAgentRadarReport | null,
  mergeConflicts: MergeConflicts | null,
  selectedPaths: ReadonlySet<string>,
  selectedBranches: ReadonlySet<string>,
): PreflightSummary {
  const normBranches = new Set([...selectedBranches].map((b) => normalizeBranch(b)).filter(Boolean));

  const involvesSelection = (path: string, branch: string | null) =>
    selectedPaths.has(path) || (branch !== null && normBranches.has(normalizeBranch(branch)));

  const semanticConflicts = (radar?.semantic_conflicts ?? []).filter(
    (c) => involvesSelection(c.worktree_a, c.branch_a) || involvesSelection(c.worktree_b, c.branch_b),
  );

  const mergeTreeConflicts = mergeTreePairsFrom(
    radar,
    mergeConflicts,
    (pair) => involvesSelection(pair.pathA, pair.branchA) || involvesSelection(pair.pathB, pair.branchB),
  );

  const csrDegraded = radar !== null && !radar.csr_graph_available;
  const csrDegradedNotice = csrDegraded
    ? "Code map (CSR) is unavailable or stale — semantic preflight is degraded, while quarantined git merge-tree checks still run."
    : null;

  return {
    semanticConflicts,
    mergeTreeConflicts,
    csrDegraded,
    csrDegradedNotice,
    hasWarnings: semanticConflicts.length > 0 || mergeTreeConflicts.length > 0 || csrDegraded,
  };
}
