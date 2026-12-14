export interface RepositoryDrafts {
  repo: string;
  paths: string[];
}

export interface DraftLeaseInfo {
  windowLabel: string;
  repo: string;
  path: string;
}

type DraftChangeListener = (repo: string, paths: string[], owner: string) => void;

// FileViewer is remounted on view and repository switches. This module-owned
// registry is the small, synchronous truth the app-close handler can inspect
// even while no editor instance is mounted.
const draftsByRepository = new Map<string, Map<string, string[]>>();
// Drafts reported by sibling windows (main <-> detached popouts) so quit
// confirmation and conflict guards never suffer split-brain across windows.
const remoteDraftsByWindow = new Map<string, Map<string, string[]>>();
const draftChangeListeners = new Set<DraftChangeListener>();

function normalizePaths(paths: readonly string[]): string[] {
  return [...new Set(paths.filter((path) => path.trim().length > 0))].sort();
}

export function onLocalEditorDraftsChange(listener: DraftChangeListener): () => void {
  draftChangeListeners.add(listener);
  return () => {
    draftChangeListeners.delete(listener);
  };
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
  for (const listener of draftChangeListeners) {
    listener(repo, normalized, owner);
  }
}

/** Updates the mirrored dirty-file list held by a sibling workspace window. */
export function setRemoteWindowDrafts(
  windowLabel: string,
  repo: string,
  paths: readonly string[],
): void {
  const normalized = normalizePaths(paths);
  const byRepo = remoteDraftsByWindow.get(windowLabel) ?? new Map<string, string[]>();
  if (normalized.length === 0) {
    byRepo.delete(repo);
    if (byRepo.size === 0) remoteDraftsByWindow.delete(windowLabel);
    return;
  }
  byRepo.set(repo, normalized);
  remoteDraftsByWindow.set(windowLabel, byRepo);
}

/** Clears all mirrored drafts for a sibling window after it closes or re-docks. */
export function clearRemoteWindowDrafts(windowLabel: string): void {
  remoteDraftsByWindow.delete(windowLabel);
}

/**
 * Returns the sibling window label currently holding an unsaved draft for
 * `(repo, filePath)`, if any — preventing split-brain concurrent edits.
 */
export function remoteDraftOwner(repo: string, filePath: string): DraftLeaseInfo | null {
  for (const [windowLabel, byRepo] of remoteDraftsByWindow.entries()) {
    const paths = byRepo.get(repo);
    if (paths && paths.includes(filePath)) {
      return { windowLabel, repo, path: filePath };
    }
  }
  return null;
}

export function hasUnsavedEditorDrafts(): boolean {
  return draftsByRepository.size > 0 || remoteDraftsByWindow.size > 0;
}

export function unsavedEditorDrafts(): RepositoryDrafts[] {
  const merged = new Map<string, Set<string>>();
  for (const [repo, owners] of draftsByRepository.entries()) {
    const set = merged.get(repo) ?? new Set<string>();
    for (const paths of owners.values()) {
      for (const path of paths) set.add(path);
    }
    merged.set(repo, set);
  }
  for (const byRepo of remoteDraftsByWindow.values()) {
    for (const [repo, paths] of byRepo.entries()) {
      const set = merged.get(repo) ?? new Set<string>();
      for (const path of paths) set.add(path);
      merged.set(repo, set);
    }
  }
  return [...merged.entries()].map(([repo, paths]) => ({
    repo,
    paths: [...paths].sort(),
  }));
}

/** Test isolation for the intentionally process-lifetime registry. */
export function clearEditorDraftRegistryForTests(): void {
  draftsByRepository.clear();
  remoteDraftsByWindow.clear();
}
