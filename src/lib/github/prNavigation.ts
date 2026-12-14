/**
 * Deep-link navigation from any PR badge (Branches, Worktrees, Work, Glance,
 * Fleet) directly into `GitHubPanel.svelte` with that pull request expanded.
 */
import { get, writable, type Readable } from "svelte/store";
import { repoStore } from "../stores/repoStore";
import { interfaceStore } from "../stores/interfaceStore";

export interface PullRequestFocusRequest {
  readonly repoPath: string;
  readonly prNumber: number;
}

const focusStore = writable<PullRequestFocusRequest | null>(null);

/** Pending PR expansion request consumed by `GitHubPanel.svelte`. */
export const pendingPullRequestFocus: Readable<PullRequestFocusRequest | null> = {
  subscribe: focusStore.subscribe,
};

/** Clears any pending PR focus request once handled. */
export function clearPendingPullRequestFocus(): void {
  focusStore.set(null);
}

/**
 * Opens a repository (if not already active) and navigates directly to its
 * Remote tab (`work` -> `remote`).
 */
export async function openRepoInRemote(repoPath: string): Promise<boolean> {
  if (!repoPath) return false;
  if (get(repoStore).currentPath !== repoPath) {
    const opened = await repoStore.openRepo(repoPath);
    if (!opened) return false;
  }
  interfaceStore.setGlobalSurface("repository");
  repoStore.setActiveTab("work", "remote");
  return true;
}

/**
 * Jumps directly to `prNumber` expanded in `GitHubPanel.svelte` for `repoPath`.
 */
export async function openPullRequestInRemote(
  repoPath: string,
  prNumber: number,
): Promise<boolean> {
  if (!repoPath || !Number.isFinite(prNumber)) return false;
  focusStore.set({ repoPath, prNumber });
  const ok = await openRepoInRemote(repoPath);
  if (!ok) focusStore.set(null);
  return ok;
}
