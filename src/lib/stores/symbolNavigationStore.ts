import { derived, get, writable } from "svelte/store";
import type { ViewTab } from "../repos/persist";
import type { SourceFreshness } from "../codeintel/types";

export const MAX_SYMBOL_NAV_HISTORY = 20;

export interface PullRequestOriginContext {
  prNumber: number;
  slug?: string;
  /** The pull-request detail tab to return to (PullRequestDetail.svelte's tabs). */
  prTab?: "overview" | "files" | "checks" | "timeline";
  scrollTop: number;
}

export interface SymbolNavigationOrigin {
  repoPath: string;
  tab: ViewTab;
  section: string | null;
  filePath: string;
  lineNumber?: number;
  symbolName: string;
  unifiedScroll?: number;
  splitScroll?: number;
  viewMode?: "unified" | "split";
  selectedLines?: number[];
  prContext?: PullRequestOriginContext | null;
  sourceFreshness?: SourceFreshness | null;
  staleReason?: string | null;
  createdAt: number;
}

export interface PendingOriginRestore {
  nonce: number;
  origin: SymbolNavigationOrigin;
}

export interface SymbolNavigationState {
  repoPath: string | null;
  stack: SymbolNavigationOrigin[];
  pendingRestore: PendingOriginRestore | null;
}

const INITIAL_STATE: SymbolNavigationState = {
  repoPath: null,
  stack: [],
  pendingRestore: null,
};

/**
 * Bounded cross-tab navigation history stack for symbol jumps from local diffs
 * (`DiffViewer`) and pull request diffs (`UnifiedPatchView`) into `FileViewer`.
 *
 * Clearing on repository switch ensures origin entries and pending scroll
 * restorations never leak across workspaces.
 */
export function createSymbolNavigationStore() {
  const { subscribe, update, set } = writable<SymbolNavigationState>(INITIAL_STATE);
  let restoreNonce = 0;

  function push(origin: Omit<SymbolNavigationOrigin, "createdAt"> & { createdAt?: number }): void {
    const entry: SymbolNavigationOrigin = {
      ...origin,
      selectedLines: origin.selectedLines ? [...origin.selectedLines] : undefined,
      prContext: origin.prContext ? { ...origin.prContext } : origin.prContext ?? null,
      createdAt: origin.createdAt ?? Date.now(),
    };

    update((state) => {
      const sameRepo = state.repoPath === entry.repoPath;
      const base = sameRepo ? state.stack : [];
      const next = [...base, entry];
      if (next.length > MAX_SYMBOL_NAV_HISTORY) {
        next.splice(0, next.length - MAX_SYMBOL_NAV_HISTORY);
      }
      return {
        repoPath: entry.repoPath,
        stack: next,
        pendingRestore: null,
      };
    });
  }

  function pop(): SymbolNavigationOrigin | null {
    let popped: SymbolNavigationOrigin | null = null;
    update((state) => {
      if (state.stack.length === 0) return state;
      const next = state.stack.slice(0, -1);
      popped = state.stack[state.stack.length - 1] ?? null;
      if (!popped) return state;
      restoreNonce += 1;
      return {
        ...state,
        stack: next,
        pendingRestore: { nonce: restoreNonce, origin: popped },
      };
    });
    return popped;
  }

  function consumeRestore(nonce: number): void {
    update((state) => {
      if (!state.pendingRestore || state.pendingRestore.nonce !== nonce) return state;
      return { ...state, pendingRestore: null };
    });
  }

  function markFresh(): void {
    update((state) => {
      if (state.stack.length === 0) return state;
      const next = state.stack.map((entry, idx) =>
        idx === state.stack.length - 1
          ? {
              ...entry,
              sourceFreshness: { fresh: true },
              staleReason: null,
            }
          : entry,
      );
      return { ...state, stack: next };
    });
  }

  function clearForRepoChange(nextRepoPath: string | null): void {
    update((state) => {
      if (state.repoPath === nextRepoPath && state.stack.length === 0 && !state.pendingRestore) {
        return state;
      }
      if (state.repoPath === nextRepoPath) {
        return state;
      }
      return {
        repoPath: nextRepoPath,
        stack: [],
        pendingRestore: null,
      };
    });
  }

  function clear(): void {
    set(INITIAL_STATE);
  }

  const top = derived({ subscribe }, (state) =>
    state.stack.length > 0 ? state.stack[state.stack.length - 1] : null,
  );

  return {
    subscribe,
    top,
    push,
    pop,
    consumeRestore,
    markFresh,
    clearForRepoChange,
    clear,
    getState: () => get({ subscribe }),
  };
}

export const symbolNavigationStore = createSymbolNavigationStore();
