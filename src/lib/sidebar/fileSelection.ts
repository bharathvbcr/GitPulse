/**
 * Pure multi-selection state for the sidebar's staged and unstaged change lists.
 *
 * Selections are mutually exclusive between `staged` and `unstaged` so every
 * batch action targets one index direction cleanly without mixing stage and
 * unstage operations.
 */

export type SelectionSection = "staged" | "unstaged";

export interface FileSelectionState {
  /** Which list owns the active selection or range anchor, or null when idle. */
  section: SelectionSection | null;
  /** Unique selected file paths within `section`. */
  paths: readonly string[];
  /** Anchor path for Shift+click range extension within `section`. */
  anchor: string | null;
}

export interface ClickModifiers {
  shiftKey?: boolean;
  metaKey?: boolean;
  ctrlKey?: boolean;
}

export interface RowClickResult {
  state: FileSelectionState;
  /** True only on plain clicks, so single-file diff preview stays intact. */
  openDiff: boolean;
}

const EMPTY_SELECTION: FileSelectionState = Object.freeze({
  section: null,
  paths: Object.freeze([]),
  anchor: null,
});

export function emptySelection(): FileSelectionState {
  return EMPTY_SELECTION;
}

export function clearSelection(): FileSelectionState {
  return EMPTY_SELECTION;
}

export function isPathSelected(
  state: FileSelectionState,
  section: SelectionSection,
  path: string,
): boolean {
  return state.section === section && state.paths.includes(path);
}

export function selectedPathsForSection(
  state: FileSelectionState,
  section: SelectionSection,
): readonly string[] {
  return state.section === section ? state.paths : [];
}

/**
 * Computes the next selection state for a row click over the currently visible
 * list (`visiblePaths`).
 *
 * - Plain click clears multi-select while keeping `anchor` on the clicked row
 *   so an immediate follow-up `Shift+click` selects the range in two steps.
 * - `Cmd/Ctrl+click` toggles the clicked row (clearing the other section if
 *   crossing between staged and unstaged).
 * - `Shift+click` selects the inclusive range from `anchor` to the clicked row
 *   over `visiblePaths` (or unions it when `Cmd/Ctrl` is also held).
 */
export function applyRowClick(
  state: FileSelectionState,
  section: SelectionSection,
  path: string,
  visiblePaths: readonly string[],
  modifiers: ClickModifiers,
): RowClickResult {
  const isToggle = Boolean(modifiers.metaKey || modifiers.ctrlKey);
  const isRange = Boolean(modifiers.shiftKey);

  if (isRange) {
    const targetIdx = visiblePaths.indexOf(path);
    if (state.section === section && state.anchor !== null && targetIdx >= 0) {
      const anchorIdx = visiblePaths.indexOf(state.anchor);
      if (anchorIdx >= 0) {
        const start = Math.min(anchorIdx, targetIdx);
        const end = Math.max(anchorIdx, targetIdx);
        const range = visiblePaths.slice(start, end + 1);
        const paths = isToggle
          ? [...new Set([...state.paths, ...range])]
          : [...new Set(range)];
        return {
          state: { section, paths, anchor: state.anchor },
          openDiff: false,
        };
      }
    }
    return {
      state: { section, paths: [path], anchor: path },
      openDiff: false,
    };
  }

  if (isToggle) {
    if (state.section !== section) {
      return {
        state: { section, paths: [path], anchor: path },
        openDiff: false,
      };
    }
    if (state.paths.includes(path)) {
      const nextPaths = state.paths.filter((entry) => entry !== path);
      if (nextPaths.length === 0) {
        return { state: EMPTY_SELECTION, openDiff: false };
      }
      const nextAnchor =
        state.anchor === path ? nextPaths[nextPaths.length - 1] : state.anchor;
      return {
        state: { section, paths: nextPaths, anchor: nextAnchor },
        openDiff: false,
      };
    }
    return {
      state: { section, paths: [...state.paths, path], anchor: path },
      openDiff: false,
    };
  }

  return {
    state: { section, paths: [], anchor: path },
    openDiff: true,
  };
}

/** Selects every visible path in `section`, clearing any selection in the other section. */
export function selectAllInSection(
  section: SelectionSection,
  visiblePaths: readonly string[],
): FileSelectionState {
  const unique = [...new Set(visiblePaths)];
  if (unique.length === 0) return EMPTY_SELECTION;
  return {
    section,
    paths: unique,
    anchor: unique[0],
  };
}

/**
 * Prunes selected paths and anchor against the currently visible staged and
 * unstaged lists after a filter change or status refresh.
 *
 * Returns `state` unchanged (same reference) when nothing was pruned so
 * reactive effects do not re-trigger unnecessarily.
 */
export function pruneSelection(
  state: FileSelectionState,
  visibleStaged: readonly string[],
  visibleUnstaged: readonly string[],
): FileSelectionState {
  if (state.section === null) return state;
  const visible = state.section === "staged" ? visibleStaged : visibleUnstaged;
  const visibleSet = new Set(visible);
  const nextPaths = state.paths.filter((path) => visibleSet.has(path));
  const nextAnchor =
    state.anchor !== null && visibleSet.has(state.anchor)
      ? state.anchor
      : (nextPaths[nextPaths.length - 1] ?? null);

  if (nextPaths.length === 0 && nextAnchor === null) {
    return EMPTY_SELECTION;
  }
  if (nextPaths.length === state.paths.length && nextAnchor === state.anchor) {
    return state;
  }
  return {
    section: state.section,
    paths: nextPaths,
    anchor: nextAnchor,
  };
}
