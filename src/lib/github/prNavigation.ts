/**
 * Deep-link navigation from passive PR badges and the inline PR quick popover
 * straight into an expanded PR card inside `GitHubPanel.svelte`.
 */
import { get, writable, type Readable } from "svelte/store";
import { repoStore } from "../stores/repoStore";
import { interfaceStore } from "../stores/interfaceStore";
import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";

export interface PullRequestNavigationTarget {
  readonly repoPath: string;
  readonly prNumber: number;
}

const pendingStore = writable<PullRequestNavigationTarget | null>(null);

export const pendingPullRequestNavigation: Readable<PullRequestNavigationTarget | null> = {
  subscribe: pendingStore.subscribe,
};

/**
 * Consumes the pending PR navigation target if it matches `repoPath`.
 * Returns the PR number to expand, or `null` if nothing is pending for this repo.
 */
export function consumePullRequestNavigation(repoPath: string): number | null {
  const current = get(pendingStore);
  if (!current || !repoPath) return null;
  const opts = { caseInsensitive: isCaseInsensitiveFs() };
  if (!sameRepo(current.repoPath, repoPath, opts)) return null;
  pendingStore.set(null);
  return current.prNumber;
}

export function clearPullRequestNavigation(): void {
  pendingStore.set(null);
}

/**
 * Navigates to the Remote panel (`work` / `remote`) for `repoPath` and requests
 * that `GitHubPanel.svelte` expand pull request `#prNumber`.
 */
export async function openPullRequestInRemote(
  repoPath: string,
  prNumber: number,
): Promise<boolean> {
  if (!repoPath || !Number.isFinite(prNumber) || prNumber <= 0) return false;
  pendingStore.set({ repoPath, prNumber });

  const currentPath = get(repoStore).currentPath;
  const opts = { caseInsensitive: isCaseInsensitiveFs() };
  if (!currentPath || !sameRepo(currentPath, repoPath, opts)) {
    const opened = await repoStore.openRepo(repoPath);
    if (!opened) {
      pendingStore.set(null);
      return false;
    }
  }

  interfaceStore.setGlobalSurface("repository");
  repoStore.setActiveTab("work", "remote");
  return true;
}
