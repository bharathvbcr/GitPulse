/**
 * Pure back/forward navigation stack for the in-diff split-pane code drawer.
 */

export interface DrawerLocation {
  filePath: string;
  line: number;
  symbolName?: string;
  targetRef: string | null;
}

export interface DrawerHistoryState {
  entries: DrawerLocation[];
  cursor: number;
}

const MAX_HISTORY_ENTRIES = 64;

export function emptyDrawerHistory(): DrawerHistoryState {
  return { entries: [], cursor: -1 };
}

export function currentDrawerLocation(state: DrawerHistoryState): DrawerLocation | null {
  if (state.cursor < 0 || state.cursor >= state.entries.length) return null;
  return state.entries[state.cursor];
}

export function canGoDrawerBack(state: DrawerHistoryState): boolean {
  return state.cursor > 0;
}

export function canGoDrawerForward(state: DrawerHistoryState): boolean {
  return state.cursor >= 0 && state.cursor < state.entries.length - 1;
}

function sameLocation(a: DrawerLocation, b: DrawerLocation): boolean {
  return (
    a.filePath === b.filePath &&
    a.line === b.line &&
    (a.targetRef ?? null) === (b.targetRef ?? null)
  );
}

/**
 * Pushes a new location onto the stack, truncating any forward entries after
 * the current cursor and avoiding duplicate consecutive entries.
 */
export function pushDrawerLocation(
  state: DrawerHistoryState,
  location: DrawerLocation,
): DrawerHistoryState {
  const normalized: DrawerLocation = {
    filePath: location.filePath,
    line: Math.max(1, Math.trunc(location.line || 1)),
    symbolName: location.symbolName,
    targetRef: location.targetRef ?? null,
  };
  const current = currentDrawerLocation(state);
  if (current && sameLocation(current, normalized)) {
    // Update symbolName label if newly provided without duplicating stack entry.
    if (normalized.symbolName && normalized.symbolName !== current.symbolName) {
      const entries = [...state.entries];
      entries[state.cursor] = normalized;
      return { entries, cursor: state.cursor };
    }
    return state;
  }
  const prefix = state.cursor >= 0 ? state.entries.slice(0, state.cursor + 1) : [];
  prefix.push(normalized);
  if (prefix.length > MAX_HISTORY_ENTRIES) {
    const trimmed = prefix.slice(prefix.length - MAX_HISTORY_ENTRIES);
    return { entries: trimmed, cursor: trimmed.length - 1 };
  }
  return { entries: prefix, cursor: prefix.length - 1 };
}

export function stepDrawerBack(state: DrawerHistoryState): DrawerHistoryState {
  if (!canGoDrawerBack(state)) return state;
  return { ...state, cursor: state.cursor - 1 };
}

export function stepDrawerForward(state: DrawerHistoryState): DrawerHistoryState {
  if (!canGoDrawerForward(state)) return state;
  return { ...state, cursor: state.cursor + 1 };
}
