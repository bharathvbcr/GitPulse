// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { SelectionKind } from "../repos/storeTypes";

/** The diff a detached window opens on: what the diff it left was showing. */
export interface PopoutDiffSelection {
  kind: SelectionKind;
  filePath: string | null;
  /** The commit; for a range, its newer end; for a stash, its entry. */
  commitId: string | null;
  /** 1-based merge parent the commit is compared with; null for the first. */
  parentIndex: number | null;
  /** The comparison's base; for a range, its older end. */
  compareBase: string | null;
  staged: boolean;
}

/** The store fields a selection is read from. */
export interface DiffSelectionState {
  selectionKind: SelectionKind;
  selectedFilePath: string | null;
  selectedCommitId: string | null;
  selectedCommitParentIndex: number | null;
  selectedCompareBase: string | null;
  selectedRangeFrom: string | null;
  selectedRangeTo: string | null;
  selectedStash: string | null;
  selectedIsStaged: boolean;
}

/** The store calls that show a selection. */
export interface DiffSelectionStore {
  selectFileDiff(filePath: string, isStaged?: boolean): Promise<void>;
  selectCommitDiff(commitId: string, parentIndex?: number | null): Promise<void>;
  selectCommitFileDiff(commitId: string, filePath: string, parentIndex?: number | null): Promise<void>;
  selectRangeDiff(from: string, to: string): Promise<void>;
  selectRangeFileDiff(from: string, to: string, filePath: string): Promise<void>;
  selectStashDiff(oid: string): Promise<void>;
  selectStashFileDiff(oid: string, filePath: string): Promise<void>;
  selectCompareDiff(base: string, target: string): Promise<void>;
  selectCompareFileDiff(base: string, target: string, filePath: string): Promise<void>;
}

const KINDS: readonly SelectionKind[] = ["file", "commit", "range", "compare", "stash"];

/** The selection with only the fields its kind uses, or null when it names no diff. */
function complete(selection: PopoutDiffSelection): PopoutDiffSelection | null {
  const { kind, filePath, commitId, parentIndex, compareBase, staged } = selection;
  const empty = { kind, filePath, commitId: null, parentIndex: null, compareBase: null, staged: false };
  switch (kind) {
    case "file":
      return filePath ? { ...empty, staged } : null;
    case "commit":
      return commitId ? { ...empty, commitId, parentIndex } : null;
    case "range":
    case "compare":
      return compareBase && commitId ? { ...empty, commitId, compareBase } : null;
    case "stash":
      return commitId ? { ...empty, commitId } : null;
  }
}

/** What the diff on screen shows, or null when nothing is selected. */
export function popoutSelectionFrom(state: DiffSelectionState): PopoutDiffSelection | null {
  const range = state.selectionKind === "range";
  return complete({
    kind: state.selectionKind,
    filePath: state.selectedFilePath || null,
    commitId: (range ? state.selectedRangeTo : (state.selectedStash ?? state.selectedCommitId)) || null,
    parentIndex: state.selectedCommitParentIndex ?? null,
    compareBase: (range ? state.selectedRangeFrom : state.selectedCompareBase) || null,
    staged: state.selectedIsStaged,
  });
}

/**
 * Adds a selection to a popout's address. The desktop app builds the same
 * query in `src-tauri/src/desktop/popout.rs`; {@link readSelectionParams}
 * reads both.
 */
export function writeSelectionParams(params: URLSearchParams, selection: PopoutDiffSelection): void {
  params.set("select", selection.kind);
  if (selection.filePath) params.set("file", selection.filePath);
  if (selection.commitId) params.set("commit", selection.commitId);
  if (selection.parentIndex !== null) params.set("parent", String(selection.parentIndex));
  if (selection.compareBase) params.set("base", selection.compareBase);
  if (selection.staged) params.set("staged", "1");
}

export function readSelectionParams(params: URLSearchParams): PopoutDiffSelection | null {
  const kind = KINDS.find((known) => known === params.get("select"));
  if (!kind) return null;
  const parent = Number(params.get("parent"));
  return complete({
    kind,
    filePath: params.get("file") || null,
    commitId: params.get("commit") || null,
    parentIndex: Number.isSafeInteger(parent) && parent > 0 ? parent : null,
    compareBase: params.get("base") || null,
    staged: params.get("staged") === "1",
  });
}

/** Shows a selection through the store, as opening it in the main window does. */
export function showPopoutSelection(store: DiffSelectionStore, selection: PopoutDiffSelection): Promise<void> {
  const { kind, filePath, commitId, parentIndex, compareBase, staged } = selection;
  if (kind === "range") {
    if (!compareBase || !commitId) return Promise.resolve();
    return filePath
      ? store.selectRangeFileDiff(compareBase, commitId, filePath)
      : store.selectRangeDiff(compareBase, commitId);
  }
  if (kind === "compare") {
    if (!compareBase || !commitId) return Promise.resolve();
    return filePath
      ? store.selectCompareFileDiff(compareBase, commitId, filePath)
      : store.selectCompareDiff(compareBase, commitId);
  }
  if (kind === "stash") {
    if (!commitId) return Promise.resolve();
    return filePath ? store.selectStashFileDiff(commitId, filePath) : store.selectStashDiff(commitId);
  }
  if (kind === "commit") {
    if (!commitId) return Promise.resolve();
    return filePath
      ? store.selectCommitFileDiff(commitId, filePath, parentIndex)
      : store.selectCommitDiff(commitId, parentIndex);
  }
  return filePath ? store.selectFileDiff(filePath, staged) : Promise.resolve();
}

/**
 * Opens a detached diff on its repository and shows the diff it was opened on.
 *
 * Waits for `ready`: a popout restores the saved workspace as it boots, which
 * replaces every open repository and would drop a selection made before it.
 */
export async function openPopoutSelection(
  store: DiffSelectionStore & { openRepo(path: string): Promise<boolean> },
  selection: PopoutDiffSelection,
  options: {
    repoPath: string | null;
    currentPath: () => string | null;
    ready: () => Promise<void>;
    cancelled: () => boolean;
  },
): Promise<void> {
  await options.ready();
  if (options.cancelled()) return;
  const { repoPath } = options;
  if (repoPath && options.currentPath() !== repoPath) {
    if (!(await store.openRepo(repoPath)) || options.cancelled()) return;
  }
  await showPopoutSelection(store, selection);
}
