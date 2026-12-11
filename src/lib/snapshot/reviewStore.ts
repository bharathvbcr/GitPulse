import { get, writable } from "svelte/store";
import { isCaseInsensitiveFs, sameRepo, type PathIdentityOptions } from "../repos/paths";
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";
import type { SnapshotReview } from "./types";

const QUARANTINE_PREFIX = "refs/gitpulse/quarantine/";

export interface QuarantineReviewState {
  readonly open: boolean;
  readonly repoPath: string | null;
  readonly activeId: string | null;
  readonly preferredBranch: string | null;
  readonly sourceThreadKey: string | null;
  readonly initialReview: SnapshotReview | null;
}

const EMPTY_STATE: QuarantineReviewState = {
  open: false,
  repoPath: null,
  activeId: null,
  preferredBranch: null,
  sourceThreadKey: null,
  initialReview: null,
};

const state = writable<QuarantineReviewState>(EMPTY_STATE);

export const snapshotReviewStore = {
  subscribe: state.subscribe,
};

/** Extracts the snapshot id from `refs/gitpulse/quarantine/<id>/<branch>` or returns a bare id. */
export function extractQuarantineId(refOrId: string): string {
  const trimmed = refOrId.trim();
  const rest = trimmed.startsWith(QUARANTINE_PREFIX)
    ? trimmed.slice(QUARANTINE_PREFIX.length)
    : trimmed;
  const slash = rest.indexOf("/");
  return slash === -1 ? rest : rest.slice(0, slash);
}

/** Dispatches the workspace import-snapshot request handled by `App.svelte`. */
export function requestSnapshotImport(): void {
  if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent("gitpulse:import-snapshot"));
  }
}

/** Opens `History → Diff` directly on a freshly imported `SnapshotReview`. */
export function setImportedReview(repoPath: string, review: SnapshotReview): void {
  state.set({
    open: true,
    repoPath,
    activeId: review.id,
    preferredBranch: review.lane,
    sourceThreadKey: null,
    initialReview: review,
  });
  interfaceStore.setGlobalSurface("repository");
  repoStore.setActiveTab("history", "diff");
}

function applyOpenReview(
  repoPath: string,
  refOrId: string | null,
  preferredBranch?: string | null,
  opts?: { threadKey?: string | null; initialReview?: SnapshotReview | null },
): void {
  const initialReview = opts?.initialReview ?? null;
  const activeId =
    refOrId && refOrId.trim().length > 0
      ? extractQuarantineId(refOrId)
      : initialReview?.id ?? null;
  state.set({
    open: true,
    repoPath,
    activeId,
    preferredBranch: preferredBranch?.trim()
      ? preferredBranch.trim()
      : initialReview?.lane ?? null,
    sourceThreadKey: opts?.threadKey ?? null,
    initialReview,
  });
  interfaceStore.setGlobalSurface("repository");
  repoStore.setActiveTab("history", "diff");
}

async function ensureRepoActive(repoPath: string): Promise<string | null> {
  const trimmed = repoPath.trim();
  if (!trimmed) return null;
  const identity: PathIdentityOptions = { caseInsensitive: isCaseInsensitiveFs() };
  const before = get(repoStore);
  if (before.currentPath && sameRepo(before.currentPath, trimmed, identity)) {
    return before.currentPath;
  }
  const existing = before.openTabs.find((tab) => sameRepo(tab.path, trimmed, identity));
  if (existing) {
    await repoStore.activateTab(existing.id);
    const after = get(repoStore);
    return after.currentPath && sameRepo(after.currentPath, trimmed, identity)
      ? after.currentPath
      : null;
  }
  const opened = await repoStore.openRepo(trimmed);
  if (!opened) return null;
  const after = get(repoStore);
  if (after.currentPath && !sameRepo(after.currentPath, trimmed, identity)) {
    return null;
  }
  if (after.currentPath === null && after.openTabs.length > 0 && !after.activeTabId) {
    return null;
  }
  return after.currentPath ?? trimmed;
}

/**
 * Activates or opens `repoPath` when needed, then navigates to `History → Diff`
 * with the quarantine review panel open for `refOrId` (or the first quarantined
 * snapshot when `refOrId` is null).
 */
export async function openQuarantineReview(
  repoPath: string,
  refOrId: string | null,
  preferredBranch?: string | null,
  opts?: { threadKey?: string | null; initialReview?: SnapshotReview | null },
): Promise<boolean> {
  const trimmed = repoPath.trim();
  if (!trimmed) return false;
  const identity: PathIdentityOptions = { caseInsensitive: isCaseInsensitiveFs() };
  const before = get(repoStore);
  if (before.currentPath && sameRepo(before.currentPath, trimmed, identity)) {
    applyOpenReview(before.currentPath, refOrId, preferredBranch, opts);
    return true;
  }
  const resolvedRepoPath = await ensureRepoActive(trimmed);
  if (!resolvedRepoPath) return false;
  applyOpenReview(resolvedRepoPath, refOrId, preferredBranch, opts);
  return true;
}

/** Closes the quarantine review panel and returns `History → Diff` to normal diff viewing. */
export function clearQuarantineReview(): void {
  state.set(EMPTY_STATE);
}
