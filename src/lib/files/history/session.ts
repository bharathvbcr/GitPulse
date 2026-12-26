// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { writable, type Readable } from "svelte/store";
import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
import { formatError } from "../../ui/formatError";
import type { FileBlob } from "../types";
import { entryKey, historyStep, indexOfEntry, shortId } from "./model";
import type { FileHistoryEntry, FileHistoryPage } from "./types";

/**
 * One open file's history: the commits read so far and the version on screen.
 * It lives as long as that file is the one shown, and is thrown away with it,
 * so nothing read for one file can reach another.
 *
 * `selected` is what was asked for and `shown` what has been read, so a slow
 * read keeps the last version on screen under its own name rather than under
 * the next one's.
 */
export type VersionView = "file" | "changes" | "compare";

export interface ShownVersion {
  entry: FileHistoryEntry;
  /** Null when the read failed, or the commit deleted the file. */
  blob: FileBlob | null;
  error: string | null;
}

export interface FileHistoryState {
  status: "loading" | "ready" | "error";
  error: string | null;
  entries: readonly FileHistoryEntry[];
  hasMore: boolean;
  loadingMore: boolean;
  /** Reading older commits failed; those already read stay. */
  moreError: string | null;
  /** HEAD moved and the list could not be read again: it may be out of date. */
  staleError: string | null;
  selected: FileHistoryEntry | null;
  shown: ShownVersion | null;
  view: VersionView;
  /** Looking for a version, or for its place in older pages. */
  finding: boolean;
  /** Why a request led nowhere. */
  note: string | null;
}

export interface FileHistoryReads {
  page(options: { path: string; revision: string | null; limit: number; skip: number }): Promise<FileHistoryPage>;
  blob(path: string, commitId: string): Promise<FileBlob>;
}

export const HISTORY_PAGE = 100;
/** Versions kept for stepping back and forth, unless one is large. */
const KEPT_VERSIONS = 6;
const KEPT_LENGTH = 4_000_000;

export interface FileHistorySession extends Readable<FileHistoryState> {
  loadMore(): Promise<void>;
  /** Reads the list again, whole; what is on screen stays until it lands. */
  reload(): Promise<void>;
  /** HEAD's commit; "" when unknown. Reads the list again when it moved. */
  setHead(head: string): void;
  select(entry: FileHistoryEntry, view?: VersionView): void;
  step(delta: 1 | -1): Promise<void>;
  /** The file as of `commitId`, where it was at `path`. The list reads on until it holds that version. */
  openAt(commitId: string, path: string): Promise<void>;
  setView(view: VersionView): void;
  retryVersion(): void;
  backToCurrent(): void;
  dispose(): void;
}

export function createFileHistorySession(
  path: string,
  reads: FileHistoryReads,
  options: { head?: string; pageSize?: number } = {},
): FileHistorySession {
  const pageSize = options.pageSize ?? HISTORY_PAGE;
  let head = options.head ?? "";
  let state: FileHistoryState = {
    status: "loading",
    error: null,
    entries: [],
    hasMore: false,
    loadingMore: false,
    moreError: null,
    staleError: null,
    selected: null,
    shown: null,
    view: "file",
    finding: false,
    note: null,
  };
  const store = writable(state);
  let disposed = false;
  let listGuard: AsyncGuard = createAsyncGuard();
  let versionGuard: AsyncGuard = createAsyncGuard();
  /** The navigation in progress; a newer one, or a direct choice, ends it. */
  let walkGuard: AsyncGuard = createAsyncGuard();
  /** The whole-list read under way, if any. */
  let listing: Promise<void> | null = null;
  let more: Promise<void> | null = null;
  const kept = new Map<string, FileBlob>();

  function patch(change: Partial<FileHistoryState>): void {
    if (disposed) return;
    state = { ...state, ...change };
    store.set(state);
  }

  /** Every page of one list starts from the same commit, so HEAD moving cannot shift them. */
  async function readPage(revision: string, skip: number, limit = pageSize, from = path): Promise<FileHistoryPage> {
    const page = await reads.page({ path: from, revision: revision || null, limit, skip });
    if (page.has_more && page.entries.length === 0) throw new Error("The history stopped short of its end.");
    return page;
  }

  function join(known: readonly FileHistoryEntry[], next: readonly FileHistoryEntry[]): FileHistoryEntry[] {
    const seen = new Set(known.map(entryKey));
    const entries = known.slice();
    for (const entry of next) {
      if (seen.has(entryKey(entry))) continue;
      seen.add(entryKey(entry));
      entries.push(entry);
    }
    return entries;
  }

  // Counted as the backend counts, before repeats are dropped.
  let skip = 0;
  let listedFrom = "";

  function reload(): Promise<void> {
    listGuard.cancel();
    const mine = (listGuard = createAsyncGuard());
    const from = head;
    const wanted = skip;
    more = null;
    patch({ loadingMore: false, moreError: null, ...(state.status === "ready" ? {} : { status: "loading", error: null }) });
    const run: Promise<void> = (async () => {
      try {
        let entries: FileHistoryEntry[] = [];
        let read = 0;
        let hasMore: boolean;
        // As many as were loaded, so the place in the list is still there.
        do {
          const page = await readPage(from, read);
          if (!mine.isLive()) return;
          entries = join(entries, page.entries);
          read += page.entries.length;
          hasMore = page.has_more;
        } while (hasMore && read < wanted);
        skip = read;
        listedFrom = from;
        patch({ status: "ready", error: null, staleError: null, entries, hasMore });
      } catch (cause) {
        if (!mine.isLive()) return;
        // A list already on screen stays, marked as possibly out of date.
        if (state.status === "ready") patch({ staleError: formatError(cause) });
        else patch({ status: "error", error: formatError(cause) });
      }
    })().finally(() => {
      if (listing === run) listing = null;
    });
    listing = run;
    return run;
  }

  function loadMore(): Promise<void> {
    if (listing) return listing;
    if (more) return more;
    if (state.status !== "ready" || !state.hasMore) return Promise.resolve();
    const mine = listGuard;
    patch({ loadingMore: true, moreError: null });
    const run: Promise<void> = (async () => {
      try {
        const page = await readPage(listedFrom, skip);
        if (!mine.isLive()) return;
        skip += page.entries.length;
        patch({ entries: join(state.entries, page.entries), hasMore: page.has_more, loadingMore: false });
      } catch (cause) {
        if (mine.isLive()) patch({ loadingMore: false, moreError: formatError(cause) });
      }
    })().finally(() => {
      if (more === run) more = null;
    });
    more = run;
    return run;
  }

  function startWalk(): AsyncGuard {
    walkGuard.cancel();
    walkGuard = createAsyncGuard();
    patch({ finding: false, note: null });
    return walkGuard;
  }

  async function show(entry: FileHistoryEntry): Promise<void> {
    versionGuard.cancel();
    const mine = (versionGuard = createAsyncGuard());
    const key = entryKey(entry);
    if (entry.change === "deleted") {
      patch({ shown: { entry, blob: null, error: null } });
      return;
    }
    const held = kept.get(key);
    if (held) {
      kept.delete(key);
      kept.set(key, held);
      patch({ shown: { entry, blob: held, error: null } });
      return;
    }
    try {
      const blob = await reads.blob(entry.path, entry.commit_id);
      if (!mine.isLive()) return;
      if ((blob.text?.length ?? 0) + (blob.base64?.length ?? 0) <= KEPT_LENGTH) kept.set(key, blob);
      for (const oldest of kept.keys()) {
        if (kept.size <= KEPT_VERSIONS) break;
        kept.delete(oldest);
      }
      patch({ shown: { entry, blob, error: null } });
    } catch (cause) {
      if (mine.isLive()) patch({ shown: { entry, blob: null, error: formatError(cause) } });
    }
  }

  function select(entry: FileHistoryEntry, view: VersionView = state.view): void {
    startWalk();
    choose(entry, view);
  }

  function choose(entry: FileHistoryEntry, view: VersionView): void {
    patch({ selected: entry, view });
    void show(entry);
  }

  function backToCurrent(): void {
    startWalk();
    versionGuard.cancel();
    patch({ selected: null, shown: null, view: "file" });
  }

  async function step(delta: 1 | -1): Promise<void> {
    const mine = startWalk();
    if (state.status === "loading") await listing;
    while (mine.isLive() && !disposed) {
      const next = historyStep(state.entries, state.selected, delta, state.hasMore);
      if (next?.to === "current") {
        if (state.selected) backToCurrent();
        return;
      }
      if (next?.to === "entry") {
        choose(next.entry, state.view);
        return;
      }
      if (!next || state.status !== "ready") return;
      await loadMore();
      if (state.moreError) return;
    }
  }

  /**
   * A version named by any commit, not only one that changed the file (a line's
   * blame names the parent of the commit that wrote it): what the file was then
   * is what the last commit to change it had left.
   */
  async function openAt(commitId: string, at: string): Promise<void> {
    const mine = startWalk();
    patch({ finding: true });
    let found = state.entries.find((entry) => entry.commit_id === commitId && entry.path === at);
    if (!found) {
      try {
        found = (await readPage(commitId, 0, 1, at)).entries[0];
      } catch (cause) {
        if (mine.isLive()) patch({ finding: false, note: `Couldn't read ${at} at ${shortId(commitId)}: ${formatError(cause)}` });
        return;
      }
      if (!mine.isLive()) return;
      if (!found) {
        patch({ finding: false, note: `No commit up to ${shortId(commitId)} has ${at}.` });
        return;
      }
    }
    choose(found, "file");
    // It is on screen; the list reads on until it can show where it is.
    if (state.status === "loading") await listing;
    while (mine.isLive() && !disposed && state.status === "ready" && indexOfEntry(state.entries, found) < 0 && state.hasMore) {
      await loadMore();
      if (state.moreError) break;
    }
    if (mine.isLive()) patch({ finding: false });
  }

  void reload();

  return {
    subscribe: store.subscribe,
    loadMore,
    reload,
    setHead(next) {
      if (next === head) return;
      head = next;
      if (next && !disposed) void reload();
    },
    select,
    step,
    openAt,
    setView: (view) => patch({ view }),
    retryVersion: () => {
      if (state.selected) void show(state.selected);
    },
    backToCurrent,
    dispose() {
      disposed = true;
      for (const guard of [listGuard, versionGuard, walkGuard]) guard.cancel();
      kept.clear();
    },
  };
}

/** The place of the shown version in the loaded list; -1 when the list does not hold it. */
export function shownIndex(state: FileHistoryState): number {
  return indexOfEntry(state.entries, state.shown?.entry ?? null);
}
