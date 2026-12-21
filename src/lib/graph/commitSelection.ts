// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Pure multi-commit selection and batch-replay ordering helpers for the commit
 * table.
 *
 * The commit table renders rows in topological newest-first order (index 0 is
 * newest). Git's `cherry-pick` and `revert` replay commits in the order listed
 * on argv, so replaying multiple commits from the graph must reverse the table
 * order to oldest-first so child commits apply on top of their ancestors.
 * Collapsed supernode rows represent spans rather than individual commits and
 * are excluded from both range selection and replay arrays.
 */

/**
 * Matches `MAX_REPLAY_COMMITS` in `src-tauri/src/engine/git_writer.rs` so the
 * UI can reject oversized batch replays before invoking Tauri IPC.
 */
export const MAX_REPLAY_COMMITS = 200;

export interface SelectableCommitRow {
  id: string;
  supernode?: unknown;
}

export interface CommitSelectionState {
  selectedIds: ReadonlySet<string>;
  anchorId: string | null;
}

export interface SelectionModifiers {
  shiftKey?: boolean;
  metaKey?: boolean;
  ctrlKey?: boolean;
}

export const EMPTY_COMMIT_SELECTION: CommitSelectionState = {
  selectedIds: new Set<string>(),
  anchorId: null,
};

/** Supernode rows expand collapsed spans; they are not replayable commits. */
export function isSelectableCommitRow(row: SelectableCommitRow): boolean {
  return !row.supernode;
}

/**
 * Applies a plain click, Cmd/Ctrl-click toggle, or Shift-click range selection
 * against the currently displayed `rows`.
 *
 * `fallbackAnchorId` seeds the anchor (and initial selection for Cmd/Ctrl-click)
 * when the user starts a multi-selection directly from the active single commit
 * without first plain-clicking it.
 */
export function applyCommitSelection(
  state: CommitSelectionState,
  rows: readonly SelectableCommitRow[],
  clickedId: string,
  modifiers: SelectionModifiers = {},
  fallbackAnchorId: string | null = null,
): CommitSelectionState {
  const clickedIndex = rows.findIndex((row) => row.id === clickedId);
  if (clickedIndex === -1 || !isSelectableCommitRow(rows[clickedIndex])) {
    return state;
  }

  const toggle = Boolean(modifiers.metaKey || modifiers.ctrlKey);
  const range = Boolean(modifiers.shiftKey);

  if (range) {
    const candidateAnchor =
      state.anchorId ?? (state.selectedIds.size === 0 ? fallbackAnchorId : null);
    const anchorIndex = candidateAnchor
      ? rows.findIndex((row) => row.id === candidateAnchor && isSelectableCommitRow(row))
      : -1;

    if (anchorIndex === -1) {
      return {
        selectedIds: new Set([clickedId]),
        anchorId: clickedId,
      };
    }

    const start = Math.min(anchorIndex, clickedIndex);
    const end = Math.max(anchorIndex, clickedIndex);
    const next = toggle ? new Set(state.selectedIds) : new Set<string>();
    for (let i = start; i <= end; i += 1) {
      const row = rows[i];
      if (row && isSelectableCommitRow(row)) {
        next.add(row.id);
      }
    }
    return {
      selectedIds: next,
      anchorId: candidateAnchor,
    };
  }

  if (toggle) {
    const next = new Set(state.selectedIds);
    if (
      next.size === 0 &&
      fallbackAnchorId &&
      rows.some((row) => row.id === fallbackAnchorId && isSelectableCommitRow(row))
    ) {
      next.add(fallbackAnchorId);
    }
    if (next.has(clickedId)) {
      next.delete(clickedId);
    } else {
      next.add(clickedId);
    }
    return {
      selectedIds: next,
      anchorId: next.size > 0 ? clickedId : null,
    };
  }

  return {
    selectedIds: new Set([clickedId]),
    anchorId: clickedId,
  };
}

/**
 * Drops any selected commit IDs or anchor that no longer exist as selectable
 * rows in `rows` (for example after a graph refresh or filter change).
 */
export function pruneCommitSelection(
  state: CommitSelectionState,
  rows: readonly SelectableCommitRow[],
): CommitSelectionState {
  if (state.selectedIds.size === 0 && state.anchorId === null) {
    return state;
  }

  const selectable = new Set<string>();
  for (const row of rows) {
    if (isSelectableCommitRow(row)) {
      selectable.add(row.id);
    }
  }

  let changed = false;
  const next = new Set<string>();
  for (const id of state.selectedIds) {
    if (selectable.has(id)) {
      next.add(id);
    } else {
      changed = true;
    }
  }

  const nextAnchor =
    state.anchorId && selectable.has(state.anchorId) ? state.anchorId : null;
  if (nextAnchor !== state.anchorId) {
    changed = true;
  }

  if (!changed) {
    return state;
  }

  return {
    selectedIds: next,
    anchorId: nextAnchor,
  };
}

/**
 * Returns selected commit IDs in topological oldest-first order derived from
 * `rows` (which is newest-first), excluding collapsed supernode rows.
 */
export function orderedReplayCommitIds(
  rows: readonly SelectableCommitRow[],
  selectedIds: ReadonlySet<string>,
): string[] {
  if (selectedIds.size === 0 || rows.length === 0) {
    return [];
  }
  const ordered: string[] = [];
  const seen = new Set<string>();
  for (let i = rows.length - 1; i >= 0; i -= 1) {
    const row = rows[i];
    if (!row || !isSelectableCommitRow(row)) continue;
    if (!selectedIds.has(row.id) || seen.has(row.id)) continue;
    seen.add(row.id);
    ordered.push(row.id);
  }
  return ordered;
}
