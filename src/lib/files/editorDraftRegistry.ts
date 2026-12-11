import { windowSyncBridge, type WindowSyncBridge } from "../windowing/syncBridge";

export interface RepositoryDrafts {
  repo: string;
  paths: string[];
}

// FileViewer is remounted on view and repository switches. This module-owned
// registry is the small, synchronous truth the app-close handler can inspect
// even while no editor instance is mounted.
const draftsByRepository = new Map<string, Map<string, string[]>>();
// Remote windows report only unsaved draft paths (never file buffer contents),
// keyed by owning windowId so closing or timing out a popout clears its entries.
const remoteDraftsByWindow = new Map<string, Map<string, string[]>>();
const activeBridges = new Set<WindowSyncBridge>();

function normalizePaths(paths: readonly string[]): string[] {
  return [...new Set(paths.filter((path) => path.trim().length > 0))].sort();
}

function localPathsForRepo(repo: string): string[] {
  const owners = draftsByRepository.get(repo);
  if (!owners) return [];
  return [...new Set([...owners.values()].flat())].sort();
}

/** Returns only this window's local unsaved drafts (never remote entries). */
export function localUnsavedEditorDrafts(): RepositoryDrafts[] {
  return [...draftsByRepository.entries()].map(([repo, owners]) => ({
    repo,
    paths: [...new Set([...owners.values()].flat())].sort(),
  }));
}

export function recordEditorDrafts(repo: string, paths: readonly string[], owner = "files"): void {
  const normalized = normalizePaths(paths);
  const owners = draftsByRepository.get(repo) ?? new Map<string, string[]>();
  if (normalized.length === 0) {
    owners.delete(owner);
    if (owners.size === 0) draftsByRepository.delete(repo);
  } else {
    owners.set(owner, normalized);
    draftsByRepository.set(repo, owners);
  }
  const combinedLocal = localPathsForRepo(repo);
  for (const bridge of activeBridges) {
    bridge.post({ type: "drafts:update", repo, paths: combinedLocal });
  }
}

/** Records or clears a remote window's unsaved draft paths for one repository. */
export function recordRemoteEditorDrafts(
  windowId: string,
  repo: string,
  paths: readonly string[],
): void {
  if (!windowId || !repo) return;
  const normalized = normalizePaths(paths);
  const byRepo = remoteDraftsByWindow.get(windowId) ?? new Map<string, string[]>();
  if (normalized.length === 0) {
    byRepo.delete(repo);
    if (byRepo.size === 0) remoteDraftsByWindow.delete(windowId);
    return;
  }
  byRepo.set(repo, normalized);
  remoteDraftsByWindow.set(windowId, byRepo);
}

/** Replaces all recorded remote drafts for `windowId` from a peer snapshot. */
export function replaceRemoteEditorDrafts(
  windowId: string,
  drafts: readonly RepositoryDrafts[],
): void {
  if (!windowId) return;
  const byRepo = new Map<string, string[]>();
  for (const entry of drafts) {
    if (!entry?.repo) continue;
    const normalized = normalizePaths(entry.paths ?? []);
    if (normalized.length > 0) byRepo.set(entry.repo, normalized);
  }
  if (byRepo.size === 0) {
    remoteDraftsByWindow.delete(windowId);
    return;
  }
  remoteDraftsByWindow.set(windowId, byRepo);
}

/** Clears every remote draft entry owned by `windowId`. */
export function clearRemoteEditorDrafts(windowId: string): void {
  remoteDraftsByWindow.delete(windowId);
}

/** Attaches a BroadcastChannel sync bridge to the draft registry. */
export function attachEditorDraftSync(bridge: WindowSyncBridge): () => void {
  activeBridges.add(bridge);
  const unsubMessages = bridge.subscribe((message) => {
    if (message.type === "drafts:snapshot") {
      replaceRemoteEditorDrafts(message.senderId, message.drafts);
    } else if (message.type === "drafts:update") {
      recordRemoteEditorDrafts(message.senderId, message.repo, message.paths);
    }
  });
  const unsubHello = bridge.onPeerHello(() => {
    const local = localUnsavedEditorDrafts();
    if (local.length > 0) {
      bridge.post({ type: "drafts:snapshot", drafts: local });
    }
  });
  const unsubGone = bridge.onPeerGone((peerId) => {
    clearRemoteEditorDrafts(peerId);
  });
  return () => {
    activeBridges.delete(bridge);
    unsubMessages();
    unsubHello();
    unsubGone();
  };
}

attachEditorDraftSync(windowSyncBridge);

export function hasUnsavedEditorDrafts(): boolean {
  return draftsByRepository.size > 0 || remoteDraftsByWindow.size > 0;
}

export function unsavedEditorDrafts(): RepositoryDrafts[] {
  const combined = new Map<string, Set<string>>();
  for (const [repo, owners] of draftsByRepository.entries()) {
    const set = combined.get(repo) ?? new Set<string>();
    for (const paths of owners.values()) {
      for (const path of paths) set.add(path);
    }
    if (set.size > 0) combined.set(repo, set);
  }
  for (const byRepo of remoteDraftsByWindow.values()) {
    for (const [repo, paths] of byRepo.entries()) {
      const set = combined.get(repo) ?? new Set<string>();
      for (const path of paths) set.add(path);
      if (set.size > 0) combined.set(repo, set);
    }
  }
  return [...combined.entries()].map(([repo, paths]) => ({
    repo,
    paths: [...paths].sort(),
  }));
}

/** Test isolation for the intentionally process-lifetime registry. */
export function clearEditorDraftRegistryForTests(): void {
  draftsByRepository.clear();
  remoteDraftsByWindow.clear();
}
