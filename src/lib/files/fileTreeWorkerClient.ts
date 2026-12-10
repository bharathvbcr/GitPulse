/**
 * Async RPC client for the dedicated file-tree Web Worker.
 *
 * - Supports generation-ID cancellation for `queryTree` and `getWindow` so
 *   rapid typing in the filter box never applies stale responses.
 * - Detects worker startup failures and runtime crashes, transitioning to an
 *   explicit error state and rejecting all in-flight promises instead of
 *   hanging the explorer in a loading spinner. Call `restart()` to recover.
 * - Falls back cleanly to an in-process async `FileTreeWorkerEngine` when
 *   `typeof Worker === "undefined"` (Vitest Node tests / SSR).
 */

import type { FileRow } from "./fileTree";
import {
  FileTreeWorkerEngine,
  type PathSearchRequest,
  type TreeLocateRequest,
  type TreeLookupRequest,
  type TreeQueryRequest,
  type TreeQueryResponse,
  type TreeSingleMatchRequest,
  type TreeWindowRequest,
  type TreeWindowResponse,
} from "./fileTreeEngine";
import type { TreeWorkerRequest, TreeWorkerResponse } from "./fileTree.worker";

type DistributiveOmit<T, K extends PropertyKey> = T extends unknown ? Omit<T, K> : never;
type RequestPayload = DistributiveOmit<TreeWorkerRequest, "id">;

export interface WorkerLike {
  postMessage(message: unknown): void;
  terminate(): void;
  onmessage: ((event: MessageEvent<TreeWorkerResponse>) => void) | null;
  onerror: ((event: ErrorEvent) => void) | null;
  onmessageerror?: ((event: MessageEvent) => void) | null;
}

export type WorkerFactory = () => WorkerLike;

interface PendingCall {
  resolve: (value: unknown) => void;
  reject: (reason: Error) => void;
}

function defaultWorkerFactory(): WorkerLike | null {
  if (typeof Worker === "undefined") return null;
  return new Worker(new URL("./fileTree.worker.ts", import.meta.url), {
    type: "module",
  });
}

export class FileTreeWorkerClient {
  private readonly factory: () => WorkerLike | null;
  private worker: WorkerLike | null = null;
  private fallbackEngine: FileTreeWorkerEngine | null = null;
  private nextId = 1;
  private readonly pending = new Map<number, PendingCall>();
  private readonly latestViewGeneration = new Map<string, number>();
  private crashedError: Error | null = null;
  private readonly crashListeners = new Set<(error: Error) => void>();

  constructor(factory: () => WorkerLike | null = defaultWorkerFactory) {
    this.factory = factory;
  }

  /** Returns the current fatal worker error, if any. */
  get error(): Error | null {
    return this.crashedError;
  }

  /** Subscribes to fatal worker crash / startup errors. */
  onCrash(listener: (error: Error) => void): () => void {
    this.crashListeners.add(listener);
    return () => this.crashListeners.delete(listener);
  }

  /** Terminates any crashed/active worker and resets error state for retry. */
  restart(): void {
    this.crashedError = null;
    if (this.worker) {
      try {
        this.worker.terminate();
      } catch {
        /* ignore terminate errors */
      }
      this.worker = null;
    }
    this.fallbackEngine = null;
    this.rejectAllPending(new Error("File tree worker restarted"));
  }

  /** Allocates the next generation ID for `viewId`, superseding older queries. */
  nextGeneration(viewId: string): number {
    const next = (this.latestViewGeneration.get(viewId) ?? 0) + 1;
    this.latestViewGeneration.set(viewId, next);
    return next;
  }

  /** True when `generation` is still the latest generation for `viewId`. */
  isLatestGeneration(viewId: string, generation: number): boolean {
    return this.latestViewGeneration.get(viewId) === generation;
  }

  private ensureBackend(): { kind: "worker"; worker: WorkerLike } | { kind: "fallback"; engine: FileTreeWorkerEngine } {
    if (this.crashedError) {
      throw this.crashedError;
    }
    if (this.worker) return { kind: "worker", worker: this.worker };
    if (this.fallbackEngine) return { kind: "fallback", engine: this.fallbackEngine };

    let created: WorkerLike | null;
    try {
      created = this.factory();
    } catch (err: unknown) {
      const error = new Error(
        `File tree worker failed to start: ${err instanceof Error ? err.message : String(err)}`,
      );
      this.handleCrash(error);
      throw error;
    }

    if (!created) {
      this.fallbackEngine = new FileTreeWorkerEngine();
      return { kind: "fallback", engine: this.fallbackEngine };
    }

    created.onmessage = (event: MessageEvent<TreeWorkerResponse>) => {
      const msg = event.data;
      const call = this.pending.get(msg.id);
      if (!call) return;
      this.pending.delete(msg.id);
      if (msg.ok) {
        call.resolve(msg.result);
      } else {
        call.reject(new Error(msg.error));
      }
    };

    created.onerror = (event: ErrorEvent | Event) => {
      const detail =
        "message" in event && typeof event.message === "string" && event.message
          ? event.message
          : "unexpected worker crash";
      this.handleCrash(new Error(`File tree worker crashed: ${detail}`));
    };

    if ("onmessageerror" in created) {
      created.onmessageerror = () => {
        this.handleCrash(new Error("File tree worker failed to deserialize a message"));
      };
    }

    this.worker = created;
    return { kind: "worker", worker: created };
  }

  private handleCrash(error: Error): void {
    this.crashedError = error;
    if (this.worker) {
      try {
        this.worker.terminate();
      } catch {
        /* ignore */
      }
      this.worker = null;
    }
    this.rejectAllPending(error);
    for (const listener of this.crashListeners) {
      try {
        listener(error);
      } catch {
        /* isolate listener failures */
      }
    }
  }

  private rejectAllPending(error: Error): void {
    for (const [, call] of this.pending) {
      call.reject(error);
    }
    this.pending.clear();
  }

  private call<T>(payload: RequestPayload): Promise<T> {
    let backend: ReturnType<FileTreeWorkerClient["ensureBackend"]>;
    try {
      backend = this.ensureBackend();
    } catch (err: unknown) {
      return Promise.reject(err instanceof Error ? err : new Error(String(err)));
    }

    if (backend.kind === "fallback") {
      return Promise.resolve().then(() => this.runFallback(backend.engine, payload) as T);
    }

    const id = this.nextId++;
    return new Promise<T>((resolve, reject) => {
      this.pending.set(id, {
        resolve: resolve as (value: unknown) => void,
        reject,
      });
      try {
        backend.worker.postMessage({ ...payload, id } as TreeWorkerRequest);
      } catch (err: unknown) {
        this.pending.delete(id);
        const error = new Error(
          `File tree worker postMessage failed: ${err instanceof Error ? err.message : String(err)}`,
        );
        this.handleCrash(error);
        reject(error);
      }
    });
  }

  private runFallback(engine: FileTreeWorkerEngine, msg: RequestPayload): unknown {
    switch (msg.type) {
      case "loadStart":
        engine.loadStart(msg.repoPath);
        return null;
      case "loadBatch":
        return engine.loadBatch(msg.repoPath, msg.paths, msg.done);
      case "setPaths":
        return engine.setPaths(msg.repoPath, msg.paths);
      case "invalidate":
        engine.invalidate(msg.repoPath);
        return null;
      case "retainOnly":
        engine.retainOnly(msg.openRepos);
        return null;
      case "disposeView":
        engine.disposeView(msg.viewId);
        return null;
      case "queryTree":
        return engine.queryTree(msg.payload);
      case "getWindow":
        return engine.getWindow(msg.payload);
      case "getAllVisibleDirPaths":
        return engine.getAllVisibleDirPaths(msg.viewId);
      case "locatePath":
        return engine.locatePath(msg.payload);
      case "getRowAt":
        return engine.getRowAt(msg.viewId, msg.index);
      case "findExactFile":
        return engine.findExactFile(msg.payload);
      case "findExactDir":
        return engine.findExactDir(msg.payload);
      case "findSoleMatch":
        return engine.findSoleMatch(msg.payload);
      case "listPathsInDir":
        return engine.listPathsInDir(msg.repoPath, msg.parentDir, msg.statusPaths);
      case "listPathsUnder":
        return engine.listPathsUnder(msg.repoPath, msg.targetPath);
      case "searchPaths":
        return engine.searchPaths(msg.payload);
      case "getRepoPaths":
        return engine.getRepoPaths(msg.repoPath);
    }
  }

  loadStart(repoPath: string): Promise<void> {
    return this.call<void>({ type: "loadStart", repoPath });
  }

  loadBatch(
    repoPath: string,
    paths: string[],
    done: boolean,
  ): Promise<{ totalFiles: number; availableExts: string[]; done: boolean }> {
    return this.call({ type: "loadBatch", repoPath, paths, done });
  }

  setPaths(
    repoPath: string,
    paths: string[],
  ): Promise<{ totalFiles: number; availableExts: string[] }> {
    return this.call({ type: "setPaths", repoPath, paths });
  }

  invalidate(repoPath?: string): Promise<void> {
    return this.call<void>({ type: "invalidate", repoPath });
  }

  retainOnly(openRepos: readonly string[]): Promise<void> {
    return this.call<void>({ type: "retainOnly", openRepos: [...openRepos] });
  }

  disposeView(viewId: string): Promise<void> {
    this.latestViewGeneration.delete(viewId);
    return this.call<void>({ type: "disposeView", viewId });
  }

  /**
   * Executes a tree filter/build/flatten/window query. Returns `null` if a
   * newer generation superseded this request while it was in flight.
   */
  async queryTree(
    payload: Omit<TreeQueryRequest, "generation"> & { generation?: number },
  ): Promise<TreeQueryResponse | null> {
    const generation =
      payload.generation !== undefined
        ? this.recordGeneration(payload.viewId, payload.generation)
        : this.nextGeneration(payload.viewId);
    const res = await this.call<TreeQueryResponse>({
      type: "queryTree",
      payload: { ...payload, generation },
    });
    if (!this.isLatestGeneration(payload.viewId, generation)) return null;
    return res;
  }

  /**
   * Fetches only the requested viewport slice of the currently flattened tree.
   * Returns `null` if superseded by a newer generation.
   */
  async getWindow(
    payload: Omit<TreeWindowRequest, "generation"> & { generation?: number },
  ): Promise<TreeWindowResponse | null> {
    const generation =
      payload.generation !== undefined
        ? this.recordGeneration(payload.viewId, payload.generation)
        : this.nextGeneration(payload.viewId);
    const res = await this.call<TreeWindowResponse>({
      type: "getWindow",
      payload: { ...payload, generation },
    });
    if (!this.isLatestGeneration(payload.viewId, generation)) return null;
    return res;
  }

  private recordGeneration(viewId: string, generation: number): number {
    const current = this.latestViewGeneration.get(viewId) ?? 0;
    if (generation > current) {
      this.latestViewGeneration.set(viewId, generation);
    }
    return generation;
  }

  getAllVisibleDirPaths(viewId: string): Promise<string[]> {
    return this.call({ type: "getAllVisibleDirPaths", viewId });
  }

  locatePath(payload: TreeLocateRequest): Promise<{ index: number; row: FileRow | null }> {
    return this.call({ type: "locatePath", payload });
  }

  getRowAt(viewId: string, index: number): Promise<FileRow | null> {
    return this.call({ type: "getRowAt", viewId, index });
  }

  findExactFile(payload: TreeLookupRequest): Promise<string | null> {
    return this.call({ type: "findExactFile", payload });
  }

  findExactDir(payload: TreeLookupRequest): Promise<string | null> {
    return this.call({ type: "findExactDir", payload });
  }

  findSoleMatch(payload: TreeSingleMatchRequest): Promise<string | null> {
    return this.call({ type: "findSoleMatch", payload });
  }

  listPathsInDir(
    repoPath: string,
    parentDir: string,
    statusPaths: readonly string[],
  ): Promise<string[]> {
    return this.call({
      type: "listPathsInDir",
      repoPath,
      parentDir,
      statusPaths: [...statusPaths],
    });
  }

  listPathsUnder(repoPath: string, targetPath: string): Promise<string[]> {
    return this.call({ type: "listPathsUnder", repoPath, targetPath });
  }

  searchPaths(payload: PathSearchRequest): Promise<string[]> {
    return this.call({ type: "searchPaths", payload });
  }

  getRepoPaths(repoPath: string): Promise<string[] | null> {
    return this.call({ type: "getRepoPaths", repoPath });
  }
}

export const fileTreeWorker = new FileTreeWorkerClient();
