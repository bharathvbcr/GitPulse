// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get, writable } from "svelte/store";
import type { PopoutDiffSelection } from "../windowing/popoutSelection";

/** Where in a diff the reader was when they jumped to a symbol's definition. */
export interface SymbolJumpOrigin {
  repoPath: string;
  /** What the diff was showing: the jump replaces the store's selection. */
  selection: PopoutDiffSelection;
  /** The file under the reader's eye, which a whole-commit selection does not name. */
  filePath: string;
  symbolName: string;
  viewMode: "unified" | "split";
  unifiedScroll: number;
  splitScroll: number;
}

/**
 * The way back from a jump-to-definition to the diff it was made from.
 *
 * One origin, not a history: a jump leaves the diff, so a second jump can only
 * start from a diff the reader has already come back to, and that diff drops
 * the older origin when it opens. A way back that outlived it would offer to
 * return to somewhere the reader had since left on purpose.
 */
export function createSymbolNavigationStore() {
  const origin = writable<SymbolJumpOrigin | null>(null);
  const restore = writable<SymbolJumpOrigin | null>(null);

  return {
    /** The diff a Return control can go back to. */
    origin: { subscribe: origin.subscribe },
    /** The place the diff on its way back has to put the reader at. */
    restore: { subscribe: restore.subscribe },
    leave(from: SymbolJumpOrigin): void {
      restore.set(null);
      origin.set(from);
    },
    /** Takes the way back: the origin is spent, and its diff restores from it. */
    goBack(): SymbolJumpOrigin | null {
      const from = get(origin);
      if (!from) return null;
      origin.set(null);
      restore.set(from);
      return from;
    },
    /** Hands the place over once. */
    consumeRestore(): SymbolJumpOrigin | null {
      const place = get(restore);
      if (place) restore.set(null);
      return place;
    },
    forget(): void {
      origin.set(null);
    },
  };
}

export const symbolNavigationStore = createSymbolNavigationStore();

/** True when `selection` is the diff `origin` was made from. */
export function isOriginSelection(
  origin: SymbolJumpOrigin,
  repoPath: string | null,
  selection: PopoutDiffSelection | null,
): boolean {
  const from = origin.selection;
  return (
    selection !== null &&
    origin.repoPath === repoPath &&
    from.kind === selection.kind &&
    from.filePath === selection.filePath &&
    from.commitId === selection.commitId &&
    from.parentIndex === selection.parentIndex &&
    from.compareBase === selection.compareBase &&
    from.staged === selection.staged
  );
}
