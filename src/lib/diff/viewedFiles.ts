/**
 * Persisted "Viewed" file tracking for DiffViewer & DiffFileRail, plus fast
 * unviewed traversal (`]f` / `[f`).
 *
 * Scoped by `(repo, commit, compareBase, staged)` and backed by Waylode's
 * WAL-mode SQLite store when running in Tauri (with content-hash invalidation
 * and live `review-comments-changed` sync across windows). Migrates legacy
 * `waylode.diff.viewed-files.v1` entries from `localStorage` on first launch,
 * and falls back to `localStorage`/in-memory when Tauri IPC is absent.
 */

import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { writable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import { entryKey, type FileRail, type RailEntry } from "./fileRail";

const STORAGE_KEY = "waylode.diff.viewed-files.v1";
const MAX_SCOPES = 64;

type ViewedRecord = Record<string, string[]>;

export interface LocalViewedFile {
  repo_path: string;
  scope_key: string;
  file_path: string;
  content_hash: string;
  viewed_at: number;
}

interface ReviewCommentsChangedPayload {
  repoPath?: string | null;
  scopeKey?: string | null;
  kind?: string;
  source?: string;
}

/**
 * Computes a deterministic 64-bit FNV-1a hex digest of diff content so editing
 * a previously viewed file changes its hash and invalidates viewed status.
 */
export function hashDiffContent(content: string): string {
  let h1 = 0x811c9dc5;
  let h2 = 0x9e3779b9;
  for (let i = 0; i < content.length; i += 1) {
    const ch = content.charCodeAt(i);
    h1 ^= ch;
    h1 = Math.imul(h1, 0x01000193);
    h2 ^= ch + ((i + 1) & 0xff);
    h2 = Math.imul(h2, 0x01000193);
  }
  return `${(h1 >>> 0).toString(16).padStart(8, "0")}${(h2 >>> 0).toString(16).padStart(8, "0")}`;
}

function inferRepoPathFromViewedScope(scopeKey: string): string | null {
  const sep = scopeKey.indexOf("\u0000");
  if (sep <= 0) return null;
  const candidate = scopeKey.slice(0, sep).trim();
  return candidate.length > 0 ? candidate : null;
}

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
  const hashesByScope = new Map<string, Map<string, string>>();
  const scopeRepos = new Map<string, string>();
  const migratedScopes = new Set<string>();
  const { subscribe, set } = writable<ViewedRecord>(state);
  let unlistenChanged: UnlistenFn | null = null;
  let listenerStarted = false;

  function hydrateHashesFromRecord(record: ViewedRecord): void {
    hashesByScope.clear();
    for (const [scope, paths] of Object.entries(record)) {
      const map = new Map<string, string>();
      for (const p of paths) map.set(p, "");
      hashesByScope.set(scope, map);
    }
  }
  hydrateHashesFromRecord(state);

  function commit(next: ViewedRecord, persistLocalStorage = true) {
    state = next;
    if (persistLocalStorage && !isTauri()) {
      writeStorage(next);
    }
    set(next);
  }

  function resolveRepoPath(scopeKey: string, explicit?: string): string | null {
    const trimmed = explicit?.trim();
    if (trimmed) {
      scopeRepos.set(scopeKey, trimmed);
      return trimmed;
    }
    const known = scopeRepos.get(scopeKey);
    if (known) return known;
    const inferred = inferRepoPathFromViewedScope(scopeKey);
    if (inferred) {
      scopeRepos.set(scopeKey, inferred);
      return inferred;
    }
    return null;
  }

  async function migrateLegacyScopeIfNeeded(repoPath: string, scopeKey: string): Promise<void> {
    if (!isTauri() || migratedScopes.has(scopeKey)) return;
    migratedScopes.add(scopeKey);
    const legacy = readStorage();
    const legacyPaths = legacy[scopeKey];
    if (!legacyPaths || legacyPaths.length === 0) return;

    let allMigrated = true;
    for (const filePath of legacyPaths) {
      try {
        await invoke("cmd_viewed_files_set", {
          repoPath,
          scopeKey,
          filePath,
          contentHash: "",
          viewed: true,
        });
      } catch {
        allMigrated = false;
      }
    }
    if (allMigrated) {
      delete legacy[scopeKey];
      writeStorage(legacy);
    }
  }

  async function refreshScopeFromHost(repoPath: string, scopeKey: string): Promise<Set<string>> {
    if (!isTauri() || !repoPath || !scopeKey) {
      return new Set(state[scopeKey] ?? []);
    }
    try {
      const rows = await invoke<LocalViewedFile[]>("cmd_viewed_files_list", {
        repoPath,
        scopeKey,
      });
      const hashMap = new Map<string, string>();
      const paths: string[] = [];
      for (const row of rows) {
        hashMap.set(row.file_path, row.content_hash);
        paths.push(row.file_path);
      }
      const next = { ...state };
      if (paths.length === 0) {
        delete next[scopeKey];
        hashesByScope.delete(scopeKey);
      } else {
        delete next[scopeKey];
        next[scopeKey] = paths;
        hashesByScope.set(scopeKey, hashMap);
      }
      commit(next, false);
      return new Set(paths);
    } catch {
      return new Set(state[scopeKey] ?? []);
    }
  }

  function ensureEventListener(): void {
    if (listenerStarted || !isTauri()) return;
    listenerStarted = true;
    void listen<ReviewCommentsChangedPayload>("review-comments-changed", (event) => {
      const payload = event.payload ?? {};
      if (payload.kind && payload.kind !== "viewed" && payload.kind !== "all") return;
      const targetScope = payload.scopeKey ?? null;
      if (targetScope) {
        const repoPath = scopeRepos.get(targetScope) ?? payload.repoPath ?? null;
        if (repoPath) {
          void refreshScopeFromHost(repoPath, targetScope);
        }
        return;
      }
      for (const [scopeKey, repoPath] of scopeRepos.entries()) {
        void refreshScopeFromHost(repoPath, scopeKey);
      }
    })
      .then((unlisten) => {
        unlistenChanged = unlisten;
      })
      .catch(() => {
        listenerStarted = false;
      });
  }

  return {
    subscribe,
    getSet(scopeKey: string): Set<string> {
      return new Set(state[scopeKey] ?? []);
    },
    getHash(scopeKey: string, path: string): string | undefined {
      return hashesByScope.get(scopeKey)?.get(path);
    },
    isViewed(scopeKey: string, path: string, currentHash?: string): boolean {
      const hashMap = hashesByScope.get(scopeKey);
      if (!hashMap || !hashMap.has(path)) return false;
      const storedHash = hashMap.get(path) ?? "";
      if (currentHash && storedHash && storedHash !== currentHash) {
        return false;
      }
      return true;
    },
    async syncScope(repoPath: string, scopeKey: string): Promise<Set<string>> {
      if (!repoPath || !scopeKey) return this.getSet(scopeKey);
      scopeRepos.set(scopeKey, repoPath);
      ensureEventListener();
      await migrateLegacyScopeIfNeeded(repoPath, scopeKey);
      return refreshScopeFromHost(repoPath, scopeKey);
    },
    setViewed(
      scopeKey: string,
      path: string,
      viewed: boolean,
      contentHash = "",
      repoPath?: string,
    ): Set<string> {
      if (!scopeKey || !path) return this.getSet(scopeKey);
      const nextSet = new Set(state[scopeKey] ?? []);
      const hashMap = new Map(hashesByScope.get(scopeKey) ?? []);
      if (viewed) {
        nextSet.add(path);
        hashMap.set(path, contentHash);
      } else {
        nextSet.delete(path);
        hashMap.delete(path);
      }
      const next = { ...state };
      if (nextSet.size === 0) {
        delete next[scopeKey];
        hashesByScope.delete(scopeKey);
      } else {
        // Re-insert at tail for simple LRU retention when capped at MAX_SCOPES.
        delete next[scopeKey];
        next[scopeKey] = [...nextSet];
        hashesByScope.set(scopeKey, hashMap);
      }
      commit(next);

      const resolvedRepo = resolveRepoPath(scopeKey, repoPath);
      if (isTauri() && resolvedRepo) {
        ensureEventListener();
        void invoke("cmd_viewed_files_set", {
          repoPath: resolvedRepo,
          scopeKey,
          filePath: path,
          contentHash,
          viewed,
        }).catch(() => {});
      }
      return nextSet;
    },
    /**
     * Compares stored content hashes for `scopeKey` against current diff hashes.
     * Any viewed file whose content hash changed is automatically unmarked so
     * edited files require re-review.
     */
    reconcileHashes(
      scopeKey: string,
      currentHashes: ReadonlyMap<string, string>,
      repoPath?: string,
    ): Set<string> {
      const hashMap = hashesByScope.get(scopeKey);
      if (!hashMap || hashMap.size === 0) return this.getSet(scopeKey);
      let changed = false;
      const nextHashMap = new Map(hashMap);
      const invalidated: string[] = [];
      const backfilled: Array<[string, string]> = [];

      for (const [filePath, storedHash] of hashMap.entries()) {
        const currentHash = currentHashes.get(filePath);
        if (!currentHash) continue;
        if (storedHash && storedHash !== currentHash) {
          nextHashMap.delete(filePath);
          invalidated.push(filePath);
          changed = true;
        } else if (!storedHash) {
          // Backfill hash for migrated legacy entries so future edits invalidate.
          nextHashMap.set(filePath, currentHash);
          backfilled.push([filePath, currentHash]);
        }
      }

      if (backfilled.length > 0 || changed) {
        hashesByScope.set(scopeKey, nextHashMap);
      }

      if (changed) {
        const next = { ...state };
        const remaining = [...nextHashMap.keys()];
        if (remaining.length === 0) {
          delete next[scopeKey];
          hashesByScope.delete(scopeKey);
        } else {
          next[scopeKey] = remaining;
        }
        commit(next);
      }

      const resolvedRepo = resolveRepoPath(scopeKey, repoPath);
      if (isTauri() && resolvedRepo) {
        ensureEventListener();
        for (const filePath of invalidated) {
          void invoke("cmd_viewed_files_set", {
            repoPath: resolvedRepo,
            scopeKey,
            filePath,
            contentHash: "",
            viewed: false,
          }).catch(() => {});
        }
        for (const [filePath, currentHash] of backfilled) {
          void invoke("cmd_viewed_files_set", {
            repoPath: resolvedRepo,
            scopeKey,
            filePath,
            contentHash: currentHash,
            viewed: true,
          }).catch(() => {});
        }
      }
      return this.getSet(scopeKey);
    },
    clearScope(scopeKey: string, repoPath?: string): void {
      if (!(scopeKey in state)) return;
      const next = { ...state };
      delete next[scopeKey];
      hashesByScope.delete(scopeKey);
      commit(next);

      const resolvedRepo = resolveRepoPath(scopeKey, repoPath);
      if (isTauri() && resolvedRepo) {
        ensureEventListener();
        void invoke("cmd_viewed_files_clear_scope", {
          repoPath: resolvedRepo,
          scopeKey,
        }).catch(() => {});
      }
    },
    reloadForTest(): void {
      unlistenChanged?.();
      unlistenChanged = null;
      listenerStarted = false;
      scopeRepos.clear();
      migratedScopes.clear();
      state = readStorage();
      hydrateHashesFromRecord(state);
      set(state);
    },
  };
}

export const viewedFilesStore = createViewedFilesStore();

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
