/**
 * Sequence-guarded client for the file-tree Web Worker.
 *
 * Keeps large tree builds (thousands to 200k paths) off the UI thread while
 * guaranteeing that superseded filter edits or repository switches cannot
 * overwrite newer state with out-of-order responses. Falls back synchronously
 * when `Worker` is unavailable (SSR, Node unit tests) or fails to start.
 */

import {
  buildFileTree,
  flattenFileTree,
  recordFileTreeBuild,
  type FileRow,
  type FileTree,
} from "./fileTree";
import type {
  FileTreeWorkerRequest,
  FileTreeWorkerResponse,
} from "./fileTree.worker";

/**
 * Path-count threshold at which callers offload tree building and flattening to
 * the Web Worker. Below this count, synchronous `$derived` builds complete in a
 * few milliseconds without worker startup or structured-clone overhead.
 */
export const FILE_TREE_WORKER_THRESHOLD = 5_000;

/** Minimal Worker surface needed by the client (also easy to fake in tests). */
export interface WorkerLike {
  onmessage: ((event: MessageEvent<FileTreeWorkerResponse>) => void) | null;
  onerror: ((event: Event | ErrorEvent) => void) | null;
  onmessageerror?: ((event: MessageEvent) => void) | null;
  postMessage(message: FileTreeWorkerRequest): void;
  terminate(): void;
}

export interface FileTreeWorkerClientOptions {
  /** Custom worker factory for tests; defaults to Vite's module Worker. */
  createWorker?: () => WorkerLike;
}

export interface FileTreeWorkerClient {
  /**
   * Builds a new tree from `paths`, retains it in the worker, and returns the
   * flattened rows. Resolves to `null` if superseded by a newer request or
   * cancelled/terminated before completion.
   */
  buildAndFlatten(
    paths: readonly string[],
    collapsed: readonly string[],
  ): Promise<FileRow[] | null>;
  /**
   * Re-flattens the previously built tree with a new collapsed directory set
   * without rebuilding the tree. Resolves to `null` if superseded or cancelled.
   */
  flatten(collapsed: readonly string[]): Promise<FileRow[] | null>;
  /** Discards any in-flight worker requests so stale responses are ignored. */
  cancelPending(): void;
  /** Terminates the underlying Web Worker and cancels all pending requests. */
  terminate(): void;
}

interface PendingRequest {
  resolve: (rows: FileRow[] | null) => void;
  fallback: () => FileRow[];
}

function defaultCreateWorker(): WorkerLike {
  return new Worker(new URL("./fileTree.worker.ts", import.meta.url), {
    type: "module",
  }) as unknown as WorkerLike;
}

export function createFileTreeWorkerClient(
  options: FileTreeWorkerClientOptions = {},
): FileTreeWorkerClient {
  let worker: WorkerLike | null = null;
  let workerDisabled = false;
  let terminated = false;
  let latestRequestId = 0;
  let fallbackTree: FileTree | null = null;
  let lastPaths: readonly string[] | null = null;
  const pending = new Map<number, PendingRequest>();

  function runSyncBuild(
    paths: readonly string[],
    collapsed: readonly string[],
  ): FileRow[] {
    const collapsedSet = new Set(collapsed);
    fallbackTree = buildFileTree(paths);
    return flattenFileTree(fallbackTree, (dirPath) => collapsedSet.has(dirPath));
  }

  function runSyncFlatten(collapsed: readonly string[]): FileRow[] {
    if (!fallbackTree) {
      if (!lastPaths) return [];
      fallbackTree = buildFileTree(lastPaths);
    }
    const collapsedSet = new Set(collapsed);
    return flattenFileTree(fallbackTree, (dirPath) => collapsedSet.has(dirPath));
  }

  function clearPendingAsStale(): void {
    for (const entry of pending.values()) {
      entry.resolve(null);
    }
    pending.clear();
  }

  function failWorkerAndFallback(): void {
    workerDisabled = true;
    if (worker) {
      worker.onmessage = null;
      worker.onerror = null;
      worker.onmessageerror = null;
      try {
        worker.terminate();
      } catch {
        // Ignore teardown errors on a broken worker.
      }
      worker = null;
    }

    // Resolve the latest in-flight request synchronously so the caller never
    // hangs on a worker startup failure; older ones are already stale.
    const latest = pending.get(latestRequestId);
    for (const [id, entry] of pending) {
      if (id !== latestRequestId) entry.resolve(null);
    }
    pending.clear();
    if (latest && !terminated) {
      latest.resolve(latest.fallback());
    }
  }

  function ensureWorker(): WorkerLike | null {
    if (workerDisabled || terminated) return null;
    if (worker) return worker;
    if (!options.createWorker && typeof Worker === "undefined") {
      workerDisabled = true;
      return null;
    }

    try {
      const instance = (options.createWorker ?? defaultCreateWorker)();
      instance.onmessage = (event: MessageEvent<FileTreeWorkerResponse>) => {
        const msg = event.data;
        if (!msg || msg.type !== "result") return;
        if (msg.builds > 0) {
          recordFileTreeBuild(msg.builds);
        }
        const entry = pending.get(msg.id);
        pending.delete(msg.id);
        if (!entry) return;
        if (terminated || msg.id !== latestRequestId) {
          entry.resolve(null);
          return;
        }
        entry.resolve(msg.rows);
      };
      instance.onerror = () => {
        failWorkerAndFallback();
      };
      instance.onmessageerror = () => {
        failWorkerAndFallback();
      };
      worker = instance;
      return worker;
    } catch {
      workerDisabled = true;
      return null;
    }
  }

  function dispatch(
    request: FileTreeWorkerRequest,
    fallback: () => FileRow[],
  ): Promise<FileRow[] | null> {
    if (terminated) return Promise.resolve(null);

    // Supersede any earlier in-flight requests immediately so callers do not
    // retain unresolved promises while the worker catches up.
    clearPendingAsStale();

    const activeWorker = ensureWorker();
    if (!activeWorker) {
      return Promise.resolve(fallback());
    }

    return new Promise<FileRow[] | null>((resolve) => {
      pending.set(request.id, { resolve, fallback });
      try {
        activeWorker.postMessage(request);
      } catch {
        failWorkerAndFallback();
      }
    });
  }

  return {
    buildAndFlatten(
      paths: readonly string[],
      collapsed: readonly string[],
    ): Promise<FileRow[] | null> {
      const id = ++latestRequestId;
      // Copy reactive Svelte proxies into plain arrays before structured clone.
      const plainPaths = Array.from(paths);
      const plainCollapsed = Array.from(collapsed);
      lastPaths = plainPaths;
      return dispatch(
        { type: "build", id, paths: plainPaths, collapsed: plainCollapsed },
        () => runSyncBuild(plainPaths, plainCollapsed),
      );
    },

    flatten(collapsed: readonly string[]): Promise<FileRow[] | null> {
      const id = ++latestRequestId;
      const plainCollapsed = Array.from(collapsed);
      return dispatch(
        { type: "flatten", id, collapsed: plainCollapsed },
        () => runSyncFlatten(plainCollapsed),
      );
    },

    cancelPending(): void {
      latestRequestId += 1;
      clearPendingAsStale();
    },

    terminate(): void {
      terminated = true;
      latestRequestId += 1;
      clearPendingAsStale();
      fallbackTree = null;
      lastPaths = null;
      if (worker) {
        worker.onmessage = null;
        worker.onerror = null;
        worker.onmessageerror = null;
        try {
          worker.terminate();
        } catch {
          // Ignore teardown errors on unmount.
        }
        worker = null;
      }
    },
  };
}
