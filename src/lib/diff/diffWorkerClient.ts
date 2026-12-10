/**
 * Typed RPC client for `diffWorker.ts` with monotonic request IDs, stale-result
 * cancellation, and automatic synchronous fallback when Web Workers are
 * unavailable (e.g. Vitest, SSR, or headless environments).
 */

import {
  computeDiffDocument,
  computeUnifiedPatchModel,
  type DiffWorkerRequest,
  type DiffWorkerResponse,
  type ParsedDiffDocument,
  type ParsedUnifiedPatchModel,
} from "./diffWorker";

export interface WorkerLike {
  onmessage: ((event: MessageEvent<DiffWorkerResponse>) => void) | null;
  onerror: ((event: ErrorEvent) => void) | null;
  postMessage(message: DiffWorkerRequest): void;
  terminate(): void;
}

export interface DiffWorkerClientOptions {
  /** Custom worker factory for tests and custom environments. */
  createWorker?: () => WorkerLike | null;
}

export class DiffRequestCancelledError extends Error {
  constructor(id: number) {
    super(`Diff worker request #${id} cancelled`);
    this.name = "DiffRequestCancelledError";
  }
}

interface PendingRequest<T> {
  resolve: (value: T) => void;
  reject: (reason: unknown) => void;
  cancelled: boolean;
}

function defaultCreateWorker(): WorkerLike | null {
  if (typeof Worker === "undefined") return null;
  try {
    return new Worker(new URL("./diffWorker.ts", import.meta.url), {
      type: "module",
    }) as unknown as WorkerLike;
  } catch {
    return null;
  }
}

export class DiffWorkerClient {
  private worker: WorkerLike | null = null;
  private workerChecked = false;
  private readonly createWorkerFn: () => WorkerLike | null;
  private nextId = 0;
  private readonly pending = new Map<number, PendingRequest<unknown>>();

  constructor(options: DiffWorkerClientOptions = {}) {
    this.createWorkerFn = options.createWorker ?? defaultCreateWorker;
  }

  /** True if a Web Worker instance is active for this client. */
  get hasWorker(): boolean {
    return this.ensureWorker() !== null;
  }

  private ensureWorker(): WorkerLike | null {
    if (this.workerChecked) return this.worker;
    this.workerChecked = true;
    const instance = this.createWorkerFn();
    if (!instance) return null;
    instance.onmessage = (event: MessageEvent<DiffWorkerResponse>) => {
      const msg = event.data;
      const entry = this.pending.get(msg.id);
      if (!entry) return;
      this.pending.delete(msg.id);
      if (entry.cancelled) return;
      if (msg.ok) {
        entry.resolve(msg.result);
      } else {
        entry.reject(new Error(msg.error));
      }
    };
    instance.onerror = (event: ErrorEvent) => {
      const err = new Error(event.message || "Diff worker encountered an error");
      for (const [, entry] of this.pending) {
        if (!entry.cancelled) entry.reject(err);
      }
      this.pending.clear();
      this.worker?.terminate();
      this.worker = null;
    };
    this.worker = instance;
    return instance;
  }

  /**
   * Cancels an in-flight request by ID so its response is discarded if it
   * arrives after a rapid file switch.
   */
  cancel(id: number): void {
    const entry = this.pending.get(id);
    if (!entry) return;
    entry.cancelled = true;
    this.pending.delete(id);
    entry.reject(new DiffRequestCancelledError(id));
  }

  /**
   * Parses a raw unified diff for `DiffViewer` off the main thread.
   * Returns both the monotonic `id` (for cancellation) and the `promise`.
   */
  parseDiff(raw: string, maxLines: number): { id: number; promise: Promise<ParsedDiffDocument> } {
    const id = ++this.nextId;
    const worker = this.ensureWorker();
    if (!worker) {
      return {
        id,
        promise: Promise.resolve().then(() => computeDiffDocument(raw, maxLines)),
      };
    }
    const promise = new Promise<ParsedDiffDocument>((resolve, reject) => {
      this.pending.set(id, {
        resolve: resolve as (value: unknown) => void,
        reject,
        cancelled: false,
      });
      worker.postMessage({ id, kind: "parseDiff", raw, maxLines });
    });
    return { id, promise };
  }

  /**
   * Parses a multi-file unified patch string for `UnifiedPatchView` off the
   * main thread.
   */
  parsePatch(patch: string): { id: number; promise: Promise<ParsedUnifiedPatchModel> } {
    const id = ++this.nextId;
    const worker = this.ensureWorker();
    if (!worker) {
      return {
        id,
        promise: Promise.resolve().then(() => computeUnifiedPatchModel(patch)),
      };
    }
    const promise = new Promise<ParsedUnifiedPatchModel>((resolve, reject) => {
      this.pending.set(id, {
        resolve: resolve as (value: unknown) => void,
        reject,
        cancelled: false,
      });
      worker.postMessage({ id, kind: "parsePatch", patch });
    });
    return { id, promise };
  }

  /** Terminates the underlying worker and rejects any pending requests. */
  dispose(): void {
    for (const [id, entry] of this.pending) {
      if (!entry.cancelled) {
        entry.cancelled = true;
        entry.reject(new DiffRequestCancelledError(id));
      }
    }
    this.pending.clear();
    this.worker?.terminate();
    this.worker = null;
    this.workerChecked = false;
  }
}

let sharedClient: DiffWorkerClient | null = null;

/** Shared singleton worker client used by DiffViewer and UnifiedPatchView. */
export function getSharedDiffWorkerClient(): DiffWorkerClient {
  if (!sharedClient) {
    sharedClient = new DiffWorkerClient();
  }
  return sharedClient;
}
