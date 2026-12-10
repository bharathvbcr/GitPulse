/**
 * Persisted "Viewed" file tracking for DiffViewer & DiffFileRail, plus fast
 * unviewed traversal (`]f` / `[f`).
 *
 * Scoped by `(repo, commit, compareBase, staged)` so switching tabs or
 * reopening a diff remembers which files have already been reviewed.
 */

import { writable } from "svelte/store";
import { entryKey, type FileRail, type RailEntry } from "./fileRail";

const STORAGE_KEY = "waylode.diff.viewed-files.v1";
const MAX_SCOPES = 64;

type ViewedRecord = Record<string, string[]>;

function readStorage(): ViewedRecord {
  try {
    const raw = globalThis.localStorage?.getItem(STORAGE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: ViewedRecord = {};
    for (const [scope, paths] of Object.entries(parsed as Record<string, unknown>)) {
      if (Array.isArray(paths)) {
        out[scope] = paths.filter((p): p is string => typeof p === "string" && p.length > 0);
      }
    }
    return out;
  } catch {
    return {};
  }
}

function writeStorage(record: ViewedRecord): void {
  try {
    const entries = Object.entries(record);
    const trimmed =
      entries.length > MAX_SCOPES
        ? Object.fromEntries(entries.slice(entries.length - MAX_SCOPES))
        : record;
    globalThis.localStorage?.setItem(STORAGE_KEY, JSON.stringify(trimmed));
  } catch {
    /* storage unavailable or quota exceeded: keep in-memory state */
  }
}

function createViewedFilesStore() {
  let state: ViewedRecord = readStorage();
  const { subscribe, set } = writable<ViewedRecord>(state);

  function commit(next: ViewedRecord) {
    state = next;
    writeStorage(next);
    set(next);
  }

  return {
    subscribe,
    getSet(scopeKey: string): Set<string> {
      return new Set(state[scopeKey] ?? []);
    },
    setViewed(scopeKey: string, path: string, viewed: boolean): Set<string> {
      if (!scopeKey || !path) return this.getSet(scopeKey);
      const nextSet = new Set(state[scopeKey] ?? []);
      if (viewed) nextSet.add(path);
      else nextSet.delete(path);
      const next = { ...state };
      if (nextSet.size === 0) {
        delete next[scopeKey];
      } else {
        // Re-insert at tail for simple LRU retention when capped at MAX_SCOPES.
        delete next[scopeKey];
        next[scopeKey] = [...nextSet];
      }
      commit(next);
      return nextSet;
    },
    clearScope(scopeKey: string): void {
      if (!(scopeKey in state)) return;
      const next = { ...state };
      delete next[scopeKey];
      commit(next);
    },
    reloadForTest(): void {
      state = readStorage();
      set(state);
    },
  };
}

export const viewedFilesStore = createViewedFilesStore();

/**
 * Builds the persisted viewed-file scope key for a pull request review drawer.
 * Including `headOid` ensures new pushes start a fresh review scope, and
 * including `selectedCommit` isolates per-commit views from `All changes`.
 */
export function prViewedScopeKey(
  repoPath: string,
  number: number,
  headOid: string,
  selectedCommit?: string | null,
): string {
  return `pr:${repoPath}:${number}:${headOid}:${selectedCommit || "all"}`;
}

/**
 * Returns the next or previous unviewed entry in `rail`, wrapping around once
 * if needed so `]f` / `[f` can always jump to remaining unviewed work.
 * Returns `null` when every entry in `rail` is already viewed.
 */
export function stepUnviewedFile(
  rail: FileRail,
  currentPath: string | null,
  currentIsStaged: boolean,
  viewedPaths: ReadonlySet<string>,
  delta: 1 | -1,
): RailEntry | null {
  const entries = rail.entries;
  if (entries.length === 0) return null;

  const isUnviewed = (entry: RailEntry) => !viewedPaths.has(entry.path);
  if (!entries.some(isUnviewed)) return null;

  const currentKey =
    currentPath !== null
      ? entryKey({
          path: currentPath,
          isStaged: rail.source === "worktree" ? currentIsStaged : false,
        })
      : null;

  const currentIdx = currentKey
    ? entries.findIndex((entry) => entryKey(entry) === currentKey)
    : -1;

  if (currentIdx < 0) {
    if (delta === 1) return entries.find(isUnviewed) ?? null;
    for (let i = entries.length - 1; i >= 0; i -= 1) {
      if (isUnviewed(entries[i])) return entries[i];
    }
    return null;
  }

  for (let step = 1; step <= entries.length; step += 1) {
    const idx = (currentIdx + delta * step + entries.length) % entries.length;
    const candidate = entries[idx];
    if (candidate && isUnviewed(candidate)) {
      if (idx === currentIdx && entries.filter(isUnviewed).length === 1) return null;
      return candidate;
    }
  }
  return null;
}
