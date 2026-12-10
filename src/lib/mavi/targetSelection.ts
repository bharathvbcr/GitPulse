/**
 * Pure helpers for local Mavi target selection: checkout occupancy checks,
 * selectable worktree filtering, MutationTarget lookup across open tabs, and
 * `repoStore.addWorktree` request building.
 */
import type { WorktreeInfo } from "../branches/types";
import { sameRepo, type PathIdentityOptions } from "../repos/paths";
import type { MutationTarget, OpenRepoTab } from "../repos/storeTypes";
import type { TerminalSessionRecord } from "../terminal/sessionRegistry";
import type { ThreadRecord } from "./threads";
import type { MaviSummary } from "./types";
import type { WorktreePlan } from "./worktreeStart";

export type LocalCheckoutMode = "current" | "existing" | "new";

export interface CheckoutOccupancy {
  readonly maviBusy: boolean;
  readonly terminalAgents: number;
  readonly occupied: boolean;
}

const DEFAULT_PATH_OPTIONS: PathIdentityOptions = { caseInsensitive: false };

/** True when a live (non-ended) local Mavi thread already holds `checkoutPath`. */
export function isCheckoutOccupiedByMavi(
  checkoutPath: string | null | undefined,
  records: readonly ThreadRecord[],
  summaryOf: (record: ThreadRecord) => MaviSummary | undefined,
  options: PathIdentityOptions = DEFAULT_PATH_OPTIONS,
): boolean {
  if (!checkoutPath) return false;
  return records.some((record) => {
    if (record.target.kind !== "local") return false;
    const phase = summaryOf(record)?.phase;
    return !!phase && phase !== "ended" && sameRepo(record.target.root, checkoutPath, options);
  });
}

/** Counts running agent terminal sessions currently working in `checkoutPath`. */
export function runningTerminalAgentsIn(
  checkoutPath: string | null | undefined,
  agents: readonly Pick<TerminalSessionRecord, "checkout" | "repoPath">[],
  options: PathIdentityOptions = DEFAULT_PATH_OPTIONS,
): number {
  if (!checkoutPath) return 0;
  return agents.filter((record) =>
    sameRepo(record.checkout ?? record.repoPath, checkoutPath, options),
  ).length;
}

/** Combined occupancy for a checkout: live Mavi threads and running terminal agents. */
export function checkoutOccupancy(
  checkoutPath: string | null | undefined,
  records: readonly ThreadRecord[],
  summaryOf: (record: ThreadRecord) => MaviSummary | undefined,
  agents: readonly Pick<TerminalSessionRecord, "checkout" | "repoPath">[],
  options: PathIdentityOptions = DEFAULT_PATH_OPTIONS,
): CheckoutOccupancy {
  const maviBusy = isCheckoutOccupiedByMavi(checkoutPath, records, summaryOf, options);
  const terminalAgents = runningTerminalAgentsIn(checkoutPath, agents, options);
  return {
    maviBusy,
    terminalAgents,
    occupied: maviBusy || terminalAgents > 0,
  };
}

/**
 * Filters `cmd_list_worktrees` output to linked checkouts that can be targeted
 * in Existing worktree mode (excluding bare, prunable, and the selected repo
 * checkout itself, which is already offered as Current checkout).
 */
export function filterSelectableWorktrees(
  worktrees: readonly WorktreeInfo[],
  selectedRepoPath: string | null | undefined,
  options: PathIdentityOptions = DEFAULT_PATH_OPTIONS,
): WorktreeInfo[] {
  return worktrees.filter((wt) => {
    if (wt.is_bare || wt.is_prunable) return false;
    if (selectedRepoPath && sameRepo(wt.path, selectedRepoPath, options)) return false;
    return true;
  });
}

/** Resolves a `MutationTarget` for `repoPath` from open tabs, with an optional fallback. */
export function resolveMutationTarget(
  repoPath: string,
  openTabs: readonly Pick<OpenRepoTab, "id" | "path">[],
  fallback: MutationTarget | null | undefined,
  options: PathIdentityOptions = DEFAULT_PATH_OPTIONS,
): MutationTarget | null {
  const tab = openTabs.find((entry) => sameRepo(entry.path, repoPath, options));
  if (tab) return { tabId: tab.id, path: tab.path };
  if (fallback && sameRepo(fallback.path, repoPath, options)) return fallback;
  return null;
}

/** Builds the `repoStore.addWorktree` request payload from a worktree plan and optional base branch. */
export function buildAddWorktreeRequest(plan: WorktreePlan, startPoint: string | null | undefined) {
  const trimmedStart = startPoint?.trim() || null;
  return {
    targetPath: plan.path,
    newBranch: plan.branch,
    startPoint: trimmedStart,
    detach: false,
    cowCaches: true,
    runHooks: false,
    zeroCopyDevmap: false,
    seedDevmap: true,
    sparsePaths: null,
  };
}
