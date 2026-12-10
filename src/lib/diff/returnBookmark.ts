import { get, writable } from "svelte/store";
import type { ViewTab } from "../repos/persist";

/**
 * A lightweight, one-shot bookmark back to the diff surface the reviewer left
 * when clicking "Open in Code" from a symbol definition peek popover.
 *
 * Kept outside `repoStore` so switching tabs does not persist transient
 * navigation history across restarts, and expires after a bounded TTL so an
 * abandoned bookmark never hijacks a much later visit to Diff.
 */
export interface DiffReturnBookmark {
  repoPath: string;
  sourceTab: ViewTab;
  sourceSection: string | null;
  filePath: string | null;
  commitId: string | null;
  isStaged: boolean;
  unifiedScroll: number;
  splitScroll: number;
  viewMode: "unified" | "split";
  at: number;
}

export interface PendingDiffScrollRestore {
  repoPath: string;
  filePath: string | null;
  commitId: string | null;
  unifiedScroll: number;
  splitScroll: number;
  viewMode: "unified" | "split";
  at: number;
}

/** How long a saved return bookmark stays offered in `FileViewer`. */
export const DIFF_RETURN_BOOKMARK_TTL_MS = 10 * 60 * 1000;

/** How long an armed scroll restore stays collectable while `DiffViewer` mounts. */
export const DIFF_RETURN_RESTORE_TTL_MS = 30_000;

const bookmarkStore = writable<DiffReturnBookmark | null>(null);
let pendingRestore: PendingDiffScrollRestore | null = null;

/** Subscribe-only view for `FileViewer` to show "Back to Diff". */
export const diffReturnBookmark = { subscribe: bookmarkStore.subscribe };

/** Records the current diff position before switching to the Code tab. */
export function saveDiffReturnBookmark(
  bookmark: Omit<DiffReturnBookmark, "at">,
  now: number = Date.now(),
): void {
  if (!bookmark.repoPath) return;
  bookmarkStore.set({
    ...bookmark,
    unifiedScroll: Number.isFinite(bookmark.unifiedScroll) && bookmark.unifiedScroll > 0 ? bookmark.unifiedScroll : 0,
    splitScroll: Number.isFinite(bookmark.splitScroll) && bookmark.splitScroll > 0 ? bookmark.splitScroll : 0,
    at: now,
  });
}

/**
 * Returns the active bookmark for `repoPath` if present and unexpired, clearing
 * an expired entry.
 */
export function readDiffReturnBookmark(
  repoPath: string | null,
  now: number = Date.now(),
): DiffReturnBookmark | null {
  const current = get(bookmarkStore);
  if (!current) return null;
  if (now - current.at > DIFF_RETURN_BOOKMARK_TTL_MS) {
    bookmarkStore.set(null);
    return null;
  }
  if (!repoPath || current.repoPath !== repoPath) return null;
  return current;
}

/**
 * Consumes the visible bookmark and arms a one-shot scroll restore for
 * `DiffViewer` when the reviewer clicks "Back to Diff".
 */
export function armDiffReturnRestore(
  repoPath: string | null,
  now: number = Date.now(),
): DiffReturnBookmark | null {
  const current = readDiffReturnBookmark(repoPath, now);
  if (!current) return null;
  bookmarkStore.set(null);
  pendingRestore = {
    repoPath: current.repoPath,
    filePath: current.filePath,
    commitId: current.commitId,
    unifiedScroll: current.unifiedScroll,
    splitScroll: current.splitScroll,
    viewMode: current.viewMode,
    at: now,
  };
  return current;
}

/**
 * Collects the armed scroll restore inside `DiffViewer` once the matching
 * repository and diff selection are mounted.
 */
export function consumeDiffReturnRestore(
  repoPath: string | null,
  filePath: string | null,
  commitId: string | null = null,
  now: number = Date.now(),
): PendingDiffScrollRestore | null {
  if (!pendingRestore) return null;
  if (now - pendingRestore.at > DIFF_RETURN_RESTORE_TTL_MS) {
    pendingRestore = null;
    return null;
  }
  if (!repoPath || pendingRestore.repoPath !== repoPath) return null;
  if (pendingRestore.commitId) {
    if (commitId !== pendingRestore.commitId) return null;
  } else if (pendingRestore.filePath && filePath && pendingRestore.filePath !== filePath) {
    return null;
  }
  const taken = pendingRestore;
  pendingRestore = null;
  return taken;
}

/** Clears both the visible bookmark and any armed scroll restore. */
export function clearDiffReturnBookmark(): void {
  bookmarkStore.set(null);
  pendingRestore = null;
}
