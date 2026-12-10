import { Channel } from "@tauri-apps/api/core";
import { get, type Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { currentHeadTip } from "../stores/headTip";
import { currentRepoPath, repoStore } from "../stores/repoStore";
import type { FolderFileListing } from "./explorerFolder";
import { statusPathKey } from "./fileStatus";
import { fileTreeWorker, type FileTreeWorkerClient } from "./fileTreeWorkerClient";

/**
 * The repository file listing (`cmd_stream_repo_files` / `cmd_list_repo_files`),
 * asked once and shared through the dedicated file-tree Web Worker.
 *
 * The backend streams sorted batches of 10,000 entries via Tauri `Channel`
 * directly into the tree worker so the main thread never holds or sorts a
 * 250,000-entry path array. Callers that only need bounded file search hits
 * (command palette, Mavi `@` mentions) query `searchRepoFiles` against the
 * worker's index instead of pulling the full path array onto the main thread.
 *
 * What changes a listing is what the Code view already re-lists on: the set of
 * changed paths (an untracked file appears there), HEAD (a checkout, pull or
 * commit), and a full hydrate of the repository (`contentRevisions`). The key
 * is built from those; a different key is a miss.
 */

/** Listings kept at once; each can be 250k+ strings inside the worker. */
export const MAX_CACHED_LISTINGS = 4;

/** Matches `RepoFileBatch` in `src-tauri/src/engine/git_reader.rs`. */
export interface RepoFileBatch {
  paths: string[];
  batch_index: number;
  total_sent: number;
  done: boolean;
}

export interface RepoIndexBatchInfo {
  batchIndex: number;
  totalSent: number;
  done: boolean;
}

export interface RepoIndexSummary {
  repoPath: string;
  totalFiles: number;
  done: boolean;
}

export interface RepoListingDeps {
  fetch: (repoPath: string) => Promise<readonly string[]>;
  /** What the listing of this repository depends on, or null if it cannot be keyed. */
  keyFor: (repoPath: string) => string | null;
  /** Optional eviction hook (e.g. freeing the Web Worker's cached path index). */
  onEvict?: (repoPath?: string) => void;
  /** Optional bulk retain hook (e.g. closing tabs). */
  onRetainOnly?: (open: ReadonlySet<string>) => void;
}

interface Entry {
  key: string;
  promise: Promise<readonly string[]>;
  list: readonly string[] | null;
}

export function createRepoListing(deps: RepoListingDeps) {
  const entries = new Map<string, Entry>();

  function current(repoPath: string): Entry | null {
    const key = deps.keyFor(repoPath);
    const entry = entries.get(repoPath);
    return key !== null && entry && entry.key === key ? entry : null;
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
        deps.onEvict?.(oldest.value);
      }
      return entry.promise;
    },

    /** Forget one repository's listing, or all of them. */
    invalidate(repoPath?: string): void {
      if (repoPath === undefined) entries.clear();
      else entries.delete(repoPath);
      deps.onEvict?.(repoPath);
    },

    /** Forget every listing whose repository is not in `open`. */
    retainOnly(open: ReadonlySet<string>): void {
      for (const repoPath of [...entries.keys()]) {
        if (!open.has(repoPath)) entries.delete(repoPath);
      }
      deps.onRetainOnly?.(open);
    },
  };
}

type RepoListing = ReturnType<typeof createRepoListing>;

/**
 * Drops a repository's listing (and its worker path index) when its tab closes.
 * The cap bounds the cache; this stops a closed repository's paths outliving
 * its tab. It follows the tab list rather than being called from the store's
 * close routine because the store cannot import this module (it reads the store).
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

function repoListingKey(repoPath: string): string | null {
  if (get(currentRepoPath) !== repoPath) return null;
  return [
    get(currentHeadTip),
    get(repoStore.contentRevisions)[repoPath] ?? "",
    statusPathKey(get(repoStore).statuses),
  ].join("\u0000");
}

interface WorkerIndexEntry {
  key: string;
  promise: Promise<RepoIndexSummary>;
  summary: RepoIndexSummary | null;
  batchListeners: Set<(info: RepoIndexBatchInfo) => void>;
}

/**
 * Streams a repository's file list into the tree worker via `cmd_stream_repo_files`
 * (falling back to `cmd_list_repo_files` if `Channel` is unavailable in a mock
 * or browser-harness environment).
 */
async function streamIntoWorker(
  repoPath: string,
  worker: FileTreeWorkerClient,
  onBatch?: (info: RepoIndexBatchInfo) => void,
): Promise<RepoIndexSummary> {
  await worker.loadStart(repoPath);

  let receivedAnyBatch = false;
  let totalFiles = 0;
  let batchChain: Promise<unknown> = Promise.resolve();

  const canUseChannel = typeof Channel === "function";
  if (canUseChannel) {
    try {
      const channel = new Channel<RepoFileBatch>();
      channel.onmessage = (batch) => {
        receivedAnyBatch = true;
        const paths = Array.isArray(batch?.paths) ? batch.paths : [];
        const done = Boolean(batch?.done);
        const batchIndex = typeof batch?.batch_index === "number" ? batch.batch_index : 0;
        const totalSent = typeof batch?.total_sent === "number" ? batch.total_sent : paths.length;
        totalFiles = totalSent;
        batchChain = batchChain.then(async () => {
          await worker.loadBatch(repoPath, paths, done);
          onBatch?.({ batchIndex, totalSent, done });
        });
      };

      const total = await invoke<number>("cmd_stream_repo_files", {
        repoPath,
        onBatch: channel,
      });
      await batchChain;
      if (receivedAnyBatch) {
        return {
          repoPath,
          totalFiles: typeof total === "number" ? total : totalFiles,
          done: true,
        };
      }
      // If a harness/mock returned a raw string[] for cmd_stream_repo_files
      // without invoking channel.onmessage, ingest it directly.
      if (Array.isArray(total)) {
        const paths = total as unknown as string[];
        await worker.setPaths(repoPath, paths);
        onBatch?.({ batchIndex: 0, totalSent: paths.length, done: true });
        return { repoPath, totalFiles: paths.length, done: true };
      }
    } catch (err: unknown) {
      // Only fall back to cmd_list_repo_files when the mock/harness does not
      // implement cmd_stream_repo_files; real backend errors must surface.
      const msg = err instanceof Error ? err.message : String(err);
      const missingStreamHandler =
        msg.includes("not found") ||
        msg.includes("Unhandled command") ||
        msg.includes("unknown command") ||
        msg.includes("not implemented");
      if (!missingStreamHandler) throw err;
    }
  }

  const list = await invoke<string[]>("cmd_list_repo_files", { repoPath });
  await worker.setPaths(repoPath, list);
  onBatch?.({ batchIndex: 0, totalSent: list.length, done: true });
  return { repoPath, totalFiles: list.length, done: true };
}

export function createWorkerRepoIndex(deps: {
  worker: FileTreeWorkerClient;
  keyFor: (repoPath: string) => string | null;
  stream?: (
    repoPath: string,
    worker: FileTreeWorkerClient,
    onBatch?: (info: RepoIndexBatchInfo) => void,
  ) => Promise<RepoIndexSummary>;
}) {
  const entries = new Map<string, WorkerIndexEntry>();
  const runStream = deps.stream ?? streamIntoWorker;

  function current(repoPath: string): WorkerIndexEntry | null {
    const key = deps.keyFor(repoPath);
    const entry = entries.get(repoPath);
    return key !== null && entry && entry.key === key ? entry : null;
  }

  return {
    peek(repoPath: string): RepoIndexSummary | null {
      return current(repoPath)?.summary ?? null;
    },

    ensure(
      repoPath: string,
      options: { force?: boolean; onBatch?: (info: RepoIndexBatchInfo) => void } = {},
    ): Promise<RepoIndexSummary> {
      const held = options.force ? null : current(repoPath);
      if (held) {
        if (options.onBatch) {
          if (held.summary) {
            options.onBatch({
              batchIndex: 0,
              totalSent: held.summary.totalFiles,
              done: true,
            });
          } else {
            held.batchListeners.add(options.onBatch);
          }
        }
        return held.promise;
      }

      const key = deps.keyFor(repoPath);
      if (key === null) {
        return runStream(repoPath, deps.worker, options.onBatch);
      }

      const batchListeners = new Set<(info: RepoIndexBatchInfo) => void>();
      if (options.onBatch) batchListeners.add(options.onBatch);

      const entry: WorkerIndexEntry = {
        key,
        summary: null,
        batchListeners,
        promise: runStream(repoPath, deps.worker, (info) => {
          for (const listener of batchListeners) listener(info);
        }),
      };

      entry.promise = entry.promise.then(
        (summary) => {
          entry.summary = summary;
          entry.batchListeners.clear();
          return summary;
        },
        (error: unknown) => {
          entry.batchListeners.clear();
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
        void deps.worker.invalidate(oldest.value).catch(() => {});
      }
      return entry.promise;
    },

    invalidate(repoPath?: string): void {
      if (repoPath === undefined) entries.clear();
      else entries.delete(repoPath);
      void deps.worker.invalidate(repoPath).catch(() => {});
    },

    retainOnly(open: ReadonlySet<string>): void {
      for (const repoPath of [...entries.keys()]) {
        if (!open.has(repoPath)) entries.delete(repoPath);
      }
      void deps.worker.retainOnly([...open]).catch(() => {});
    },
  };
}

const workerRepoIndex = createWorkerRepoIndex({
  worker: fileTreeWorker,
  keyFor: repoListingKey,
});

const repoListing = createRepoListing({
  fetch: async (repoPath) => {
    await workerRepoIndex.ensure(repoPath);
    const paths = await fileTreeWorker.getRepoPaths(repoPath);
    return paths ?? [];
  },
  keyFor: repoListingKey,
  onEvict: (repoPath) => workerRepoIndex.invalidate(repoPath),
  onRetainOnly: (open) => workerRepoIndex.retainOnly(open),
});

releaseListingsOfClosedTabs(repoListing, repoStore);

export const ensureRepoIndex = workerRepoIndex.ensure;
export const peekRepoIndex = workerRepoIndex.peek;

/**
 * Searches the worker's cached path index for `repoPath`, returning only the
 * top matching paths instead of pulling the full path array onto the main thread.
 */
export async function searchRepoFiles(
  repoPath: string,
  options: { query: string; priorityPaths?: readonly string[]; limit?: number },
): Promise<string[]> {
  await workerRepoIndex.ensure(repoPath);
  return fileTreeWorker.searchPaths({
    repoPath,
    query: options.query,
    priorityPaths: options.priorityPaths,
    limit: options.limit,
  });
}

export const listRepoFiles = repoListing.list;
export const peekRepoListing = repoListing.peek;
export const invalidateRepoListing = repoListing.invalidate;

/** Lists files inside a non-git folder through the bounded read-only backend command. */
export function listFolderFiles(folderPath: string): Promise<FolderFileListing> {
  return invoke<FolderFileListing>("cmd_list_folder_files", { folderPath });
}
