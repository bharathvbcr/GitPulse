import { get, writable, type Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { currentHeadTip } from "../stores/headTip";
import { currentRepoPath, repoStore } from "../stores/repoStore";
import type { FolderFileListing } from "./explorerFolder";
import { statusMembershipKey, type StatusLike } from "./fileStatus";
import type { RepoFileListing } from "./types";

export type { RepoFileListing };

/**
 * The repository file listing (`cmd_list_repo_files`) and lazy directory
 * expansion (`cmd_list_repo_dir`), asked once and shared.
 *
 * The Code view, the command palette, Mavi `@` autocomplete, and repository
 * logo discovery all want the same listing. One owner answers them all: a
 * listing is reused while nothing that could change file membership has
 * changed.
 *
 * What changes a listing is HEAD (a checkout, pull or commit), a full hydrate
 * of the repository (`contentRevisions`), or membership-changing status entries
 * (untracked, added, deleted, renamed, or copied paths — debounced so rapid
 * file-creation bursts coalesce). Pure edits to already-tracked files never
 * invalidate the cached listing.
 *
 * Only the repository on screen is cached, because only it has that key. A
 * request for any other repository goes straight to the backend. A failed
 * read is never kept, so an error cannot be served back as a listing, and a
 * caller that wants a fresh read (Retry) says `force`.
 */

/** Listings kept at once; each can be up to 200k strings. */
export const MAX_CACHED_LISTINGS = 4;

/** Maximum cached directory slices kept per repository entry. */
export const MAX_CACHED_DIRS_PER_REPO = 64;

/** Debounce window for membership-changing status invalidations (ms). */
export const MEMBERSHIP_INVALIDATION_DEBOUNCE_MS = 250;

export interface RepoListingDeps {
  fetch: (repoPath: string) => Promise<RepoFileListing>;
  fetchDir?: (repoPath: string, prefix: string) => Promise<RepoFileListing>;
  /** What the listing of this repository depends on, or null if it cannot be keyed. */
  keyFor: (repoPath: string) => string | null;
}

interface DirEntry {
  promise: Promise<RepoFileListing>;
  listing: RepoFileListing | null;
}

interface Entry {
  key: string;
  promise: Promise<RepoFileListing> | null;
  listing: RepoFileListing | null;
  dirs: Map<string, DirEntry>;
}

function normalizeDirPrefix(prefix: string): string {
  return prefix.replace(/\/+$/, "");
}

export function createRepoListing(deps: RepoListingDeps) {
  const entries = new Map<string, Entry>();

  function current(repoPath: string): Entry | null {
    const key = deps.keyFor(repoPath);
    const entry = entries.get(repoPath);
    return key !== null && entry && entry.key === key ? entry : null;
  }

  function ensureEntry(repoPath: string, key: string): Entry {
    const existing = entries.get(repoPath);
    if (existing && existing.key === key) {
      entries.delete(repoPath);
      entries.set(repoPath, existing);
      return existing;
    }
    const entry: Entry = { key, promise: null, listing: null, dirs: new Map() };
    entries.delete(repoPath);
    entries.set(repoPath, entry);
    while (entries.size > MAX_CACHED_LISTINGS) {
      const oldest = entries.keys().next();
      if (oldest.done) break;
      entries.delete(oldest.value);
    }
    return entry;
  }

  return {
    /** The listing if one is held for the repository's current key, else null. Never fetches. */
    peek(repoPath: string): RepoFileListing | null {
      return current(repoPath)?.listing ?? null;
    },

    /** The directory slice if one is held for the repository's current key, else null. Never fetches. */
    peekDir(repoPath: string, prefix: string): RepoFileListing | null {
      const normalized = normalizeDirPrefix(prefix);
      return current(repoPath)?.dirs.get(normalized)?.listing ?? null;
    },

    /** The listing: held, joined while it is being read, or read now. */
    list(repoPath: string, options: { force?: boolean } = {}): Promise<RepoFileListing> {
      const held = options.force ? null : current(repoPath);
      if (held?.promise) return held.promise;
      const key = deps.keyFor(repoPath);
      if (key === null) return deps.fetch(repoPath);
      const entry = options.force
        ? (() => {
            entries.delete(repoPath);
            return ensureEntry(repoPath, key);
          })()
        : ensureEntry(repoPath, key);
      const pending = deps.fetch(repoPath).then(
        (listing) => {
          entry.listing = listing;
          return listing;
        },
        (error: unknown) => {
          if (entries.get(repoPath) === entry && entry.promise === pending) {
            entry.promise = null;
            entry.listing = null;
            if (entry.dirs.size === 0) entries.delete(repoPath);
          }
          throw error;
        },
      );
      entry.promise = pending;
      return pending;
    },

    /** Directory-scoped listing: held, joined while in flight, or read now. */
    listDir(
      repoPath: string,
      prefix: string,
      options: { force?: boolean } = {},
    ): Promise<RepoFileListing> {
      if (!deps.fetchDir) {
        return Promise.reject(new Error("Directory listing is not configured"));
      }
      const normalized = normalizeDirPrefix(prefix);
      const key = deps.keyFor(repoPath);
      if (key === null) return deps.fetchDir(repoPath, normalized);
      const entry = ensureEntry(repoPath, key);
      const heldDir = options.force ? null : entry.dirs.get(normalized);
      if (heldDir) return heldDir.promise;

      const dirEntry: DirEntry = {
        listing: null,
        promise: deps.fetchDir(repoPath, normalized),
      };
      dirEntry.promise = dirEntry.promise.then(
        (listing) => {
          dirEntry.listing = listing;
          return listing;
        },
        (error: unknown) => {
          if (entry.dirs.get(normalized) === dirEntry) {
            entry.dirs.delete(normalized);
          }
          throw error;
        },
      );
      entry.dirs.delete(normalized);
      entry.dirs.set(normalized, dirEntry);
      while (entry.dirs.size > MAX_CACHED_DIRS_PER_REPO) {
        const oldest = entry.dirs.keys().next();
        if (oldest.done) break;
        entry.dirs.delete(oldest.value);
      }
      return dirEntry.promise;
    },

    /** Forget one repository's listing and directory slices, or all of them. */
    invalidate(repoPath?: string): void {
      if (repoPath === undefined) entries.clear();
      else entries.delete(repoPath);
    },

    /** Forget every listing whose repository is not in `open`. */
    retainOnly(open: ReadonlySet<string>): void {
      for (const repoPath of [...entries.keys()]) if (!open.has(repoPath)) entries.delete(repoPath);
    },
  };
}

type RepoListing = ReturnType<typeof createRepoListing>;

/**
 * Debounces membership-changing status invalidations (untracked/added/deleted/
 * renamed paths) while ignoring pure edits to already-tracked files. Switching
 * repositories adopts the new repository's key immediately without debounce.
 */
export function createDebouncedMembershipTracker(options: {
  debounceMs?: number;
  onCommit?: (repoPath: string, key: string) => void;
} = {}) {
  const debounceMs = options.debounceMs ?? MEMBERSHIP_INVALIDATION_DEBOUNCE_MS;
  let activeRepo: string | null = null;
  let committedKey = "";
  let pendingKey: string | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;

  function clearPending() {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
    pendingKey = null;
  }

  return {
    observe(
      repoPath: string | null,
      statuses: readonly Pick<StatusLike, "path" | "status_code">[],
    ): void {
      const nextKey = repoPath ? statusMembershipKey(statuses) : "";
      if (repoPath !== activeRepo) {
        clearPending();
        activeRepo = repoPath;
        committedKey = nextKey;
        return;
      }
      if (!repoPath) return;
      if (nextKey === committedKey) {
        clearPending();
        return;
      }
      if (nextKey === pendingKey) return;
      clearPending();
      pendingKey = nextKey;
      const targetRepo = repoPath;
      timer = setTimeout(() => {
        timer = null;
        if (activeRepo !== targetRepo) return;
        committedKey = nextKey;
        pendingKey = null;
        options.onCommit?.(targetRepo, nextKey);
      }, debounceMs);
    },

    currentKey(repoPath: string): string {
      return repoPath === activeRepo ? committedKey : "";
    },

    dispose(): void {
      clearPending();
    },
  };
}

/**
 * Drops a repository's listing when its tab closes. The cap bounds the cache;
 * this stops a closed repository's 200k strings outliving its tab. It follows
 * the tab list rather than being called from the store's close routine because
 * the store cannot import this module (it reads the store). `openTabs` keeps
 * its identity until a tab opens, closes or moves, so most publishes return at
 * the first line.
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

const listingRevisionStore = writable(0);

/** Increments whenever a debounced membership-changing status invalidates the active listing. */
export const repoListingRevision: Readable<number> = {
  subscribe: listingRevisionStore.subscribe,
};

const membershipTracker = createDebouncedMembershipTracker({
  onCommit: () => {
    listingRevisionStore.update((n) => n + 1);
  },
});

let lastObservedRepo: string | null = null;
let lastObservedStatuses: readonly StatusLike[] | null = null;
repoStore.subscribe((state) => {
  const repoPath = state.repoPath;
  const statuses = state.statuses;
  if (repoPath === lastObservedRepo && statuses === lastObservedStatuses) return;
  lastObservedRepo = repoPath;
  lastObservedStatuses = statuses;
  membershipTracker.observe(repoPath, statuses);
});

const repoListing = createRepoListing({
  fetch: (repoPath) => invoke<RepoFileListing>("cmd_list_repo_files", { repoPath }),
  fetchDir: (repoPath, prefix) => invoke<RepoFileListing>("cmd_list_repo_dir", { repoPath, prefix }),
  keyFor: (repoPath) => {
    if (get(currentRepoPath) !== repoPath) return null;
    return [
      get(currentHeadTip),
      get(repoStore.contentRevisions)[repoPath] ?? "",
      membershipTracker.currentKey(repoPath),
    ].join("\u0000");
  },
});

releaseListingsOfClosedTabs(repoListing, repoStore);

export const listRepoFiles = repoListing.list;
export const peekRepoListing = repoListing.peek;
export const listRepoDir = repoListing.listDir;
export const peekRepoDir = repoListing.peekDir;
export const invalidateRepoListing = repoListing.invalidate;

/** Lists files inside a non-git folder through the bounded read-only backend command. */
export function listFolderFiles(folderPath: string): Promise<FolderFileListing> {
  return invoke<FolderFileListing>("cmd_list_folder_files", { folderPath });
}
