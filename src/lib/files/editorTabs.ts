/**
 * VS Code-style editor tabs: a single preview tab is reused on single-click
 * browse; double-click (or an explicit pin) promotes it to a permanent tab.
 */

import { formatPathParts } from "./formatPath";
import { isAtOrUnder, remapPath } from "./fileOps";

export interface EditorTab {
  path: string;
  name: string;
  preview: boolean;
}

export interface EditorTabState {
  tabs: EditorTab[];
  active: string | null;
}

function makeTab(path: string, preview: boolean): EditorTab {
  return { path, name: formatPathParts(path).name, preview };
}

export function emptyEditorTabs(): EditorTabState {
  return { tabs: [], active: null };
}

/**
 * Single-click: reuse or replace the preview tab. Pinned matches just activate.
 * `isDirty` says whether a path owns unsaved work (the drafts live in the
 * open-file store, not in the tabs).
 */
export function openPreview(
  state: EditorTabState,
  path: string,
  isDirty: (path: string) => boolean = () => false,
): EditorTabState {
  if (!path) return state;
  // A preview becomes permanent as soon as it owns unsaved work. This keeps a
  // subsequent single-click browse from becoming a destructive operation.
  const currentTabs = state.tabs.map((tab) =>
    tab.preview && isDirty(tab.path) ? { ...tab, preview: false } : tab,
  );
  const existing = currentTabs.findIndex((tab) => tab.path === path);
  if (existing >= 0) {
    return { ...state, tabs: currentTabs, active: path };
  }
  const previewIdx = currentTabs.findIndex((tab) => tab.preview);
  const next = makeTab(path, true);
  if (previewIdx >= 0) {
    const tabs = currentTabs.slice();
    tabs[previewIdx] = next;
    return { ...state, tabs, active: path };
  }
  return { ...state, tabs: [...currentTabs, next], active: path };
}

/** Double-click / pin: keep a dedicated tab that browse will not replace. */
export function openPinned(state: EditorTabState, path: string): EditorTabState {
  if (!path) return state;
  const existing = state.tabs.findIndex((tab) => tab.path === path);
  if (existing >= 0) {
    return { ...pinEditorTab(state, path), active: path };
  }
  return { ...state, tabs: [...state.tabs, makeTab(path, false)], active: path };
}

/** Pin an existing tab without changing the user's current selection. */
export function pinEditorTab(state: EditorTabState, path: string): EditorTabState {
  const existing = state.tabs.findIndex((tab) => tab.path === path);
  if (existing < 0 || !state.tabs[existing]?.preview) return state;
  const tabs = state.tabs.map((tab, index) =>
    index === existing ? { ...tab, preview: false } : tab,
  );
  return { ...state, tabs };
}

/** Activate an already-open tab without changing its preview/pinned state. */
export function activateEditorTab(state: EditorTabState, path: string): EditorTabState {
  if (!path || !state.tabs.some((tab) => tab.path === path)) return state;
  if (state.active === path) return state;
  return { ...state, active: path };
}

export function closeEditorTab(state: EditorTabState, path: string): EditorTabState {
  const idx = state.tabs.findIndex((tab) => tab.path === path);
  if (idx < 0) return state;
  const tabs = state.tabs.filter((tab) => tab.path !== path);
  if (state.active !== path) return { tabs, active: state.active };
  const neighbor = tabs[Math.min(idx, tabs.length - 1)];
  return { tabs, active: neighbor?.path ?? null };
}

/**
 * Close exactly the tabs captured by an earlier request. Tabs opened while an
 * asynchronous save or confirmation was pending are deliberately preserved.
 */
export function closeEditorTabs(
  state: EditorTabState,
  paths: readonly string[],
): EditorTabState {
  const closing = new Set(paths);
  let next = state;
  for (const tab of state.tabs) {
    if (closing.has(tab.path)) next = closeEditorTab(next, tab.path);
  }
  return next;
}


/** Dirty paths among the exact tabs an operation intends to remove, in tab order. */
export function dirtyEditorTabPaths(
  state: EditorTabState,
  candidatePaths: readonly string[],
  isDirty: (path: string) => boolean,
): string[] {
  const candidates = new Set(candidatePaths);
  return state.tabs
    .filter((tab) => candidates.has(tab.path) && isDirty(tab.path))
    .map((tab) => tab.path);
}

/**
 * Updates open tabs and the active selection when `from` (a file or directory)
 * moves to `to`. Exact matches and descendants under `from/` are remapped;
 * if a tab already existed at the destination path, the two merge into one
 * tab that stays pinned if either was pinned.
 */
export function remapEditorTabs(
  state: EditorTabState,
  from: string,
  to: string,
): EditorTabState {
  if (!from || !to || from === to) return state;
  let changed = false;
  const tabs: EditorTab[] = [];
  const indexByPath = new Map<string, number>();
  for (const tab of state.tabs) {
    const nextPath = isAtOrUnder(tab.path, from) ? remapPath(tab.path, from, to) : tab.path;
    if (nextPath !== tab.path) changed = true;
    const existingIdx = indexByPath.get(nextPath);
    if (existingIdx !== undefined) {
      changed = true;
      const existing = tabs[existingIdx];
      tabs[existingIdx] = { ...existing, preview: existing.preview && tab.preview };
      continue;
    }
    indexByPath.set(nextPath, tabs.length);
    tabs.push(
      nextPath === tab.path
        ? tab
        : { ...tab, path: nextPath, name: formatPathParts(nextPath).name },
    );
  }
  const active =
    state.active && isAtOrUnder(state.active, from)
      ? remapPath(state.active, from, to)
      : state.active;
  if (active !== state.active) changed = true;
  return changed ? { tabs, active } : state;
}

/**
 * Closes every tab at `path` or nested under `path/`, falling back to a
 * surviving neighbor when the active tab is among those removed.
 */
export function closeEditorTabsUnder(
  state: EditorTabState,
  path: string,
): EditorTabState {
  if (!path) return state;
  const victims = state.tabs
    .filter((tab) => isAtOrUnder(tab.path, path))
    .map((tab) => tab.path);
  if (victims.length === 0) return state;
  return closeEditorTabs(state, victims);
}
