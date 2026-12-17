import { get, type Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { currentHeadTip } from "../stores/headTip";
import { currentRepoPath, repoStore } from "../stores/repoStore";
import type { FolderFileListing } from "./explorerFolder";
import { statusPathKey } from "./fileStatus";

/**
 * The canonical frontend owner for repository file catalog IPC:
 *
 * - `cmd_list_repo_dir`: bounded per-directory immediate-children slices from
 *   the Rust prefix-indexed file catalog (used by File Explorer and logo discovery).
 * - `cmd_search_repo_files`: server-side ranked path search in Rust (used by
 *   File Explorer filtering, Command Palette `files` mode, and Mavi `@` mentions).
 * - `cmd_list_repo_files`: retained compatibility wrapper for small listings.
 *
 * Per-directory slices are cached by `(repoPath, key, prefix, cursor, limit)`
 * while HEAD, content revision, and status membership are unchanged, dropped on
 * tab close (`releaseListingsOfClosedTabs`) and on idle memory shedding
 * (`invalidateRepoListing`). Failed reads are never cached and always reject
 * loudly so callers surface explicit errors.
 */

/** Repositories kept in the frontend cache at once. */
export const MAX_CACHED_LISTINGS = 4;

/** Maximum entries requested in one `cmd_list_repo_dir` page. */
export const MAX_DIR_PAGE_LIMIT = 500;
export const DEFAULT_DIR_PAGE_LIMIT = 200;

/** Maximum matches requested in one `cmd_search_repo_files` call. */
export const MAX_SEARCH_LIMIT = 500;
export const DEFAULT_SEARCH_LIMIT = 100;

export interface RepoDirEntry {
  readonly name: string;
  readonly path: string;
  readonly kind: "dir" | "file";
  readonly entry_count: number;
}

export interface RepoDirListing {
  readonly prefix: string;
  readonly entries: readonly RepoDirEntry[];
  readonly total_entries: number;
  readonly next_cursor: number | null;
  readonly total_files: number;
  readonly truncated: boolean;
}

export interface RepoFileSearchResult {
  readonly files: readonly string[];
  readonly total_matches: number;
  readonly truncated: boolean;
  readonly catalog_truncated: boolean;
}

export interface ListRepoDirOptions {
  cursor?: number;
  limit?: number;
  force?: boolean;
}

export interface SearchRepoFilesOptions {
  limit?: number;
  priorityPaths?: readonly string[];
}

export interface RepoListingDeps {
  fetch: (repoPath: string) => Promise<readonly string[]>;
  fetchDir?: (
    repoPath: string,
    prefix: string,
    cursor: number,
    limit: number,
    force: boolean,
  ) => Promise<RepoDirListing>;
  search?: (
    repoPath: string,
    query: string,
    limit: number,
    priorityPaths?: readonly string[],
  ) => Promise<RepoFileSearchResult>;
  /** What the listing of this repository depends on, or null if it cannot be keyed. */
  keyFor: (repoPath: string) => string | null;
}

interface Entry {
  key: string;
  promise: Promise<readonly string[]>;
  list: readonly string[] | null;
}

interface DirPageEntry {
  promise: Promise<RepoDirListing>;
  listing: RepoDirListing | null;
}

interface RepoDirCache {
  key: string;
  pages: Map<string, DirPageEntry>;
}

function normalizeDirPrefix(prefix: string): string {
  return prefix.replaceAll("\\", "/").replace(/^\/+|\/+$/g, "");
}

function clampLimit(limit: number | undefined, fallback: number, max: number): number {
  if (typeof limit !== "number" || !Number.isFinite(limit)) return fallback;
  return Math.max(1, Math.min(Math.floor(limit), max));
}

function dirPageKey(prefix: string, cursor: number, limit: number): string {
  return `${prefix}\u0000${cursor}\u0000${limit}`;
}

export function createRepoListing(deps: RepoListingDeps) {
  const entries = new Map<string, Entry>();
  const dirEntries = new Map<string, RepoDirCache>();

  function current(repoPath: string): Entry | null {
    const key = deps.keyFor(repoPath);
    const entry = entries.get(repoPath);
    return key !== null && entry && entry.key === key ? entry : null;
  }

  function currentDirCache(repoPath: string): RepoDirCache | null {
    const key = deps.keyFor(repoPath);
    const entry = dirEntries.get(repoPath);
    return key !== null && entry && entry.key === key ? entry : null;
  }

  function touchDirCache(repoPath: string, key: string): RepoDirCache {
    const existing = dirEntries.get(repoPath);
    if (existing && existing.key === key) {
      dirEntries.delete(repoPath);
      dirEntries.set(repoPath, existing);
      return existing;
    }
    const fresh: RepoDirCache = { key, pages: new Map() };
    dirEntries.delete(repoPath);
    dirEntries.set(repoPath, fresh);
    while (dirEntries.size > MAX_CACHED_LISTINGS) {
      const oldest = dirEntries.keys().next();
      if (oldest.done) break;
      dirEntries.delete(oldest.value);
    }
    return fresh;
  }

  return {
    /** The listing if one is held for the repository's current key, else null. Never fetches. */
    peek(repoPath: string): readonly string[] | null {
      return current(repoPath)?.list ?? null;
    },

    /** The listing: held, joined while it is being read, or read now. */
    list(repoPath: string, options: { force?: boolean } = {}): Promise<readonly string[]> {
      const held = options.force ? null : current(repoPath);
      if (held) return held.promise;
      const key = deps.keyFor(repoPath);
      if (key === null) return deps.fetch(repoPath);
      const entry: Entry = { key, list: null, promise: deps.fetch(repoPath) };
      entry.promise = entry.promise.then(
        (list) => {
          entry.list = list;
          return list;
        },
        (error: unknown) => {
          if (entries.get(repoPath) === entry) entries.delete(repoPath);
          throw error;
        },
      );
      entries.delete(repoPath);
      entries.set(repoPath, entry);
      while (entries.size > MAX_CACHED_LISTINGS) {
        const oldest = entries.keys().next();
        if (oldest.done) break;
        entries.delete(oldest.value);
      }
      return entry.promise;
    },

    /** A cached directory page if held for the repository's current key, else null. Never fetches. */
    peekDir(
      repoPath: string,
      prefix = "",
      options: Pick<ListRepoDirOptions, "cursor" | "limit"> = {},
    ): RepoDirListing | null {
      const cache = currentDirCache(repoPath);
      if (!cache) return null;
      const normPrefix = normalizeDirPrefix(prefix);
      const cursor = Math.max(0, Math.floor(options.cursor ?? 0));
      const limit = clampLimit(options.limit, DEFAULT_DIR_PAGE_LIMIT, MAX_DIR_PAGE_LIMIT);
      return cache.pages.get(dirPageKey(normPrefix, cursor, limit))?.listing ?? null;
    },

    /** Immediate children of a repository directory prefix, cached per page. */
    listDir(
      repoPath: string,
      prefix = "",
      options: ListRepoDirOptions = {},
    ): Promise<RepoDirListing> {
      if (!deps.fetchDir) {
        return Promise.reject(new Error("Directory listing provider is not configured"));
      }
      const normPrefix = normalizeDirPrefix(prefix);
      const cursor = Math.max(0, Math.floor(options.cursor ?? 0));
      const limit = clampLimit(options.limit, DEFAULT_DIR_PAGE_LIMIT, MAX_DIR_PAGE_LIMIT);
      const force = options.force === true;
      const pageKey = dirPageKey(normPrefix, cursor, limit);

      if (force) {
        dirEntries.delete(repoPath);
      } else {
        const held = currentDirCache(repoPath)?.pages.get(pageKey);
        if (held) return held.promise;
      }

      const key = deps.keyFor(repoPath);
      if (key === null) {
        return deps.fetchDir(repoPath, normPrefix, cursor, limit, force);
      }

      const repoCache = touchDirCache(repoPath, key);
      const pageEntry: DirPageEntry = {
        listing: null,
        promise: deps.fetchDir(repoPath, normPrefix, cursor, limit, force),
      };
      pageEntry.promise = pageEntry.promise.then(
        (listing) => {
          pageEntry.listing = listing;
          return listing;
        },
        (error: unknown) => {
          if (repoCache.pages.get(pageKey) === pageEntry) {
            repoCache.pages.delete(pageKey);
          }
          throw error;
        },
      );
      repoCache.pages.set(pageKey, pageEntry);
      return pageEntry.promise;
    },

    /** Server-side ranked file search over the repository's Rust file catalog. */
    searchFiles(
      repoPath: string,
      query: string,
      options: SearchRepoFilesOptions = {},
    ): Promise<RepoFileSearchResult> {
      if (!deps.search) {
        return Promise.reject(new Error("File search provider is not configured"));
      }
      const limit = clampLimit(options.limit, DEFAULT_SEARCH_LIMIT, MAX_SEARCH_LIMIT);
      return deps.search(repoPath, query, limit, options.priorityPaths);
    },

    /** Forget one repository's cached listings and directory slices, or all of them. */
    invalidate(repoPath?: string): void {
      if (repoPath === undefined) {
        entries.clear();
        dirEntries.clear();
      } else {
        entries.delete(repoPath);
        dirEntries.delete(repoPath);
      }
    },

    /** Forget every cached listing whose repository is not in `open`. */
    retainOnly(open: ReadonlySet<string>): void {
      for (const repoPath of [...entries.keys()]) {
        if (!open.has(repoPath)) entries.delete(repoPath);
      }
      for (const repoPath of [...dirEntries.keys()]) {
        if (!open.has(repoPath)) dirEntries.delete(repoPath);
      }
    },
  };
}

type RepoListing = ReturnType<typeof createRepoListing>;

/**
 * Drops a repository's cached listings and directory slices when its tab closes.
 */
export function releaseListingsOfClosedTabs(
  listing: Pick<RepoListing, "retainOnly">,
  source: Readable<{ openTabs: readonly { path: string }[] }>,
): () => void {
  let seen: readonly { path: string }[] | null = null;
  return source.subscribe(({ openTabs }) => {
    if (openTabs === seen) return;
    seen = openTabs;
    listing.retainOnly(new Set(openTabs.map((tab) => tab.path)));
  });
}

const repoListing = createRepoListing({
  fetch: (repoPath) => invoke<string[]>("cmd_list_repo_files", { repoPath }),
  fetchDir: (repoPath, prefix, cursor, limit, force) =>
    invoke<RepoDirListing>("cmd_list_repo_dir", { repoPath, prefix, cursor, limit, force }),
  search: (repoPath, query, limit, priorityPaths) =>
    invoke<RepoFileSearchResult>("cmd_search_repo_files", {
      repoPath,
      query,
      limit,
      priorityPaths: priorityPaths && priorityPaths.length > 0 ? [...priorityPaths] : null,
    }),
  keyFor: (repoPath) => {
    if (get(currentRepoPath) !== repoPath) return null;
    return [
      get(currentHeadTip),
      get(repoStore.contentRevisions)[repoPath] ?? "",
      statusPathKey(get(repoStore).statuses),
    ].join("\u0000");
  },
});

releaseListingsOfClosedTabs(repoListing, repoStore);

export const listRepoFiles = repoListing.list;
export const peekRepoListing = repoListing.peek;
export const listRepoDir = repoListing.listDir;
export const peekRepoDir = repoListing.peekDir;
export const searchRepoFiles = repoListing.searchFiles;
export const invalidateRepoListing = repoListing.invalidate;

/** Lists files inside a non-git folder through the bounded read-only backend command. */
export function listFolderFiles(folderPath: string): Promise<FolderFileListing> {
  return invoke<FolderFileListing>("cmd_list_folder_files", { folderPath });
}
