/**
 * Session-only deep-link target for opening a specific pull request expanded
 * inside `GitHubPanel.svelte` on the Work > Remote tab.
 *
 * Follows `agents/scope.ts`: nothing is persisted across launches, and the
 * panel clears the target as soon as it consumes it.
 */
import { get, writable, type Readable } from "svelte/store";
import { repoStore } from "../stores/repoStore";
import { interfaceStore } from "../stores/interfaceStore";
import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";

export interface PullRequestTarget {
  readonly repoPath: string;
  readonly prNumber: number;
}

const target = writable<PullRequestTarget | null>(null);

export const pendingPullRequestTarget: Readable<PullRequestTarget | null> = {
  subscribe: target.subscribe,
};

/** Clears any queued pull request deep-link target. */
export function clearPendingPullRequestTarget(): void {
  target.set(null);
}

/**
 * Opens `repoPath` when it is not already the active repository, dismisses any
 * global surface (such as Fleet), switches to Work > Remote, and queues
 * `prNumber` (when given) so `GitHubPanel.svelte` expands and scrolls to it.
 */
export async function openPullRequestInRemote(
  repoPath: string,
  prNumber?: number | null,
): Promise<boolean> {
  const trimmed = typeof repoPath === "string" ? repoPath.trim() : "";
  if (!trimmed) return false;

  const current = get(repoStore).currentPath;
  const pathOpts = { caseInsensitive: isCaseInsensitiveFs() };
  if (!current || !sameRepo(current, trimmed, pathOpts)) {
    const opened = await repoStore.openRepo(trimmed);
    if (!opened) return false;
  }

  if (typeof prNumber === "number" && Number.isInteger(prNumber) && prNumber > 0) {
    target.set({ repoPath: trimmed, prNumber });
  } else {
    target.set(null);
  }

  interfaceStore.setGlobalSurface("repository");
  repoStore.setActiveTab("work", "remote");
  return true;
}
