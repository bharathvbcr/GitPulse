import type { WorktreeInfo } from "../branches/types";
import type { CollisionRisk } from "../insights/types";
import type { NonStandardRefInventory } from "../ops/model";

export interface LocalLaneCollision {
  worktreePath: string;
  branch: string;
  overlappingFiles: string[];
}

export interface PrLocalLanesSummary {
  baseBranch: string;
  collidingWorktrees: LocalLaneCollision[];
  activeAgentWorktrees: WorktreeInfo[];
  pendingProposals: string[];
}

const PROPOSAL_PREFIX = "refs/gitpulse/proposals/";

/**
 * Computes the 16-char lowercase hex SHA-256 prefix for a branch name,
 * matching Rust `land_proposals::branch_proposal_hash`.
 */
export async function branchProposalHashHex(branch: string): Promise<string | null> {
  const normalized = branch.replace(/^refs\/heads\//, "").trim();
  if (!normalized || typeof crypto === "undefined" || !crypto.subtle) return null;
  const data = new TextEncoder().encode(normalized);
  const digest = await crypto.subtle.digest("SHA-256", data);
  const bytes = new Uint8Array(digest);
  let hex = "";
  for (let i = 0; i < 8; i++) {
    hex += bytes[i].toString(16).padStart(2, "0");
  }
  return hex;
}

/**
 * Summarizes local agent worktrees, colliding worktrees from `cmd_collision_risk`,
 * and pending Pure-ODB conflict proposals targeting `baseBranch`.
 */
export async function summarizePrLocalLanes(
  baseBranch: string,
  worktrees: readonly WorktreeInfo[],
  risk: CollisionRisk | null,
  inventory: NonStandardRefInventory | null,
): Promise<PrLocalLanesSummary> {
  const normalizedBase = baseBranch.replace(/^refs\/heads\//, "").trim();
  const baseHash = await branchProposalHashHex(normalizedBase);

  const pendingProposals: string[] = [];
  for (const ns of inventory?.namespaces ?? []) {
    for (const sample of ns.samples ?? []) {
      if (!sample.refname.startsWith(PROPOSAL_PREFIX)) continue;
      if (baseHash) {
        if (sample.refname.startsWith(`${PROPOSAL_PREFIX}${baseHash}/`)) {
          pendingProposals.push(sample.refname);
        }
      } else {
        pendingProposals.push(sample.refname);
      }
    }
  }

  const branchByPath = new Map<string, string>();
  const activeAgentWorktrees: WorktreeInfo[] = [];
  for (const wt of worktrees) {
    const branch = wt.branch?.trim() ?? "";
    branchByPath.set(wt.path, branch || wt.name);
    if (!wt.is_main && branch && (branch.startsWith("gitpulse/") || branch.startsWith("mavi/") || wt.dirty_files > 0)) {
      activeAgentWorktrees.push(wt);
    }
  }

  const filesByWorktree = new Map<string, Set<string>>();
  for (const item of risk?.items ?? []) {
    for (const wtPath of item.worktrees ?? []) {
      let set = filesByWorktree.get(wtPath);
      if (!set) {
        set = new Set<string>();
        filesByWorktree.set(wtPath, set);
      }
      set.add(item.path);
    }
  }

  const collidingWorktrees: LocalLaneCollision[] = [];
  for (const [wtPath, files] of filesByWorktree.entries()) {
    collidingWorktrees.push({
      worktreePath: wtPath,
      branch: branchByPath.get(wtPath) ?? wtPath,
      overlappingFiles: Array.from(files).sort(),
    });
  }
  collidingWorktrees.sort((a, b) => a.branch.localeCompare(b.branch));

  return {
    baseBranch: normalizedBase,
    collidingWorktrees,
    activeAgentWorktrees,
    pendingProposals,
  };
}
