// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * VS Code-style editor tabs: a single preview tab is reused on single-click
 * browse; double-click (or an explicit pin) promotes it to a permanent tab.
 */

import { formatPathParts } from "./formatPath";

export interface EditorTab {
  path: string;
  name: string;
  preview: boolean;
  /** `"diff"` shows the file's uncommitted changes. Absent for the file itself. */
  kind?: "diff";
}

export interface EditorTabState {
  tabs: EditorTab[];
  /** The key of the shown tab (`editorTabKey`): for a file tab, its path. */
  active: string | null;
}

/** No path holds a NUL, so a diff tab's key can never be a file's path. */
const DIFF_KEY_PREFIX = "\u0000diff\u0000";

/** What names a tab within its strip. A file and its diff can both be open. */
export function editorTabKey(tab: Pick<EditorTab, "path" | "kind">): string {
  return tab.kind === "diff" ? diffTabKey(tab.path) : tab.path;
}

export function diffTabKey(path: string): string {
  return `${DIFF_KEY_PREFIX}${path}`;
}

function makeTab(path: string, preview: boolean): EditorTab {
  return { path, name: formatPathParts(path).name, preview };
}

/** The tab on screen, or undefined in an empty strip. */
export function activeEditorTab(state: EditorTabState): EditorTab | undefined {
  return state.active === null ? undefined : state.tabs.find((tab) => editorTabKey(tab) === state.active);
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
  const existing = currentTabs.findIndex((tab) => editorTabKey(tab) === path);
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
  const existing = state.tabs.findIndex((tab) => editorTabKey(tab) === path);
  if (existing >= 0) {
    return { ...pinEditorTab(state, path), active: path };
  }
  return { ...state, tabs: [...state.tabs, makeTab(path, false)], active: path };
}

/** Opens (or returns to) the tab showing `path`'s uncommitted changes. It is kept, so browsing never replaces it. */
export function openDiffTab(state: EditorTabState, path: string): EditorTabState {
  if (!path) return state;
  const key = diffTabKey(path);
  if (state.tabs.some((tab) => editorTabKey(tab) === key)) return { ...state, active: key };
  return { ...state, tabs: [...state.tabs, { ...makeTab(path, false), kind: "diff" }], active: key };
}

/** Pin an existing tab without changing the user's current selection. */
export function pinEditorTab(state: EditorTabState, path: string): EditorTabState {
  const existing = state.tabs.findIndex((tab) => editorTabKey(tab) === path);
  if (existing < 0 || !state.tabs[existing]?.preview) return state;
  const tabs = state.tabs.map((tab, index) =>
    index === existing ? { ...tab, preview: false } : tab,
  );
  return { ...state, tabs };
}

/** Activate an already-open tab without changing its preview/pinned state. */
export function activateEditorTab(state: EditorTabState, path: string): EditorTabState {
  if (!path || !state.tabs.some((tab) => editorTabKey(tab) === path)) return state;
  if (state.active === path) return state;
  return { ...state, active: path };
}

export function closeEditorTab(state: EditorTabState, path: string): EditorTabState {
  const idx = state.tabs.findIndex((tab) => editorTabKey(tab) === path);
  if (idx < 0) return state;
  const tabs = state.tabs.filter((tab) => editorTabKey(tab) !== path);
  if (state.active !== path) return { tabs, active: state.active };
  const neighbor = tabs[Math.min(idx, tabs.length - 1)];
  return { tabs, active: neighbor ? editorTabKey(neighbor) : null };
}

/**
 * Close exactly the tabs (by key) captured by an earlier request. Tabs opened while an
 * asynchronous save or confirmation was pending are deliberately preserved.
 */
export function closeEditorTabs(
  state: EditorTabState,
  keys: readonly string[],
): EditorTabState {
  const closing = new Set(keys);
  let next = state;
  for (const tab of state.tabs) {
    const key = editorTabKey(tab);
    if (closing.has(key)) next = closeEditorTab(next, key);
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
    .filter((tab) => tab.kind !== "diff" && candidates.has(tab.path) && isDirty(tab.path))
    .map((tab) => tab.path);
}
