import {
  currentWindowLabel,
  isWindowStateHubActive,
  onWindowStateDelta,
  onWindowStateHydrate,
  syncSetEditorDrafts,
  type EditorDraftsByWindow,
} from "../sync/windowStateHub";

export interface RepositoryDrafts {
  repo: string;
  paths: string[];
}

// FileViewer is remounted on view and repository switches. This module-owned
// registry is the small, synchronous truth the app-close handler can inspect
// even while no editor instance is mounted. In Tauri multi-window mode, local
// edits are reported to Rust's WindowStateHub per window label and remote
// windows' drafts are projected here so `hasUnsavedEditorDrafts()` reflects
// every open window and clears immediately on `WindowEvent::Destroyed`.
const draftsByRepository = new Map<string, Map<string, string[]>>();
let remoteDraftsByWindow: EditorDraftsByWindow = {};

function applyHubDrafts(allDrafts: EditorDraftsByWindow): void {
  remoteDraftsByWindow = allDrafts;
}

onWindowStateHydrate((snapshot) => {
  applyHubDrafts(snapshot.editorDrafts ?? {});
});

onWindowStateDelta((delta) => {
  if (delta.editorDrafts !== undefined) {
    applyHubDrafts(delta.editorDrafts);
  }
});

export function recordEditorDrafts(repo: string, paths: readonly string[], owner = "files"): void {
  const normalized = [...new Set(paths.filter((path) => path.trim().length > 0))].sort();
  const owners = draftsByRepository.get(repo) ?? new Map<string, string[]>();
  if (normalized.length === 0) {
    owners.delete(owner);
    if (owners.size === 0) draftsByRepository.delete(repo);
  } else {
    owners.set(owner, normalized);
    draftsByRepository.set(repo, owners);
  }
  if (isWindowStateHubActive()) {
    void syncSetEditorDrafts(repo, owner, normalized);
  }
}

export function hasUnsavedEditorDrafts(): boolean {
  if (draftsByRepository.size > 0) return true;
  const selfLabel = currentWindowLabel();
  for (const [label, repos] of Object.entries(remoteDraftsByWindow)) {
    if (label === selfLabel) continue;
    for (const owners of Object.values(repos)) {
      for (const paths of Object.values(owners)) {
        if (paths.length > 0) return true;
      }
    }
  }
  return false;
}

export function unsavedEditorDrafts(): RepositoryDrafts[] {
  const merged = new Map<string, Set<string>>();
  for (const [repo, owners] of draftsByRepository.entries()) {
    const set = merged.get(repo) ?? new Set<string>();
    for (const paths of owners.values()) {
      for (const path of paths) set.add(path);
    }
    if (set.size > 0) merged.set(repo, set);
  }
  const selfLabel = currentWindowLabel();
  for (const [label, repos] of Object.entries(remoteDraftsByWindow)) {
    if (label === selfLabel) continue;
    for (const [repo, owners] of Object.entries(repos)) {
      const set = merged.get(repo) ?? new Set<string>();
      for (const paths of Object.values(owners)) {
        for (const path of paths) set.add(path);
      }
      if (set.size > 0) merged.set(repo, set);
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
  remoteDraftsByWindow = {};
}
